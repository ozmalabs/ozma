#!/usr/bin/env python3
"""Transcode a pinned real source on the GTX 1660 SUPER and qualify Kodi playback.

This local receiver qualification does not stage media in Jellyfin or mutate a
provider. It serves one temporary transcode over a private ephemeral HTTP
listener, refuses to replace an active Kodi session, verifies Kodi's exact
item/stream readback and advancing position, then stops only that item.
"""

from __future__ import annotations

import argparse
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import hashlib
import base64
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT), str(ROOT / "scripts")]
from qualify_jellyfin_delta_selectivity import SAMPLE_BYTES, SAMPLE_SHA256, SAMPLE_URL, download_sample

GPU_UUID = "GPU-e88e2536-789f-8b56-b2c0-db9e1197497b"
GPU_INDEX = "0"
QUALIFICATION_SECONDS = 22
RUN_STAMP = datetime.now().astimezone().strftime("%Y%m%dT%H%M%S")
EVIDENCE = Path.home() / ".config/ozma/media-qualification/evidence" / (
    f"real-source-nvenc-kodi-{datetime.now().astimezone().date().isoformat()}"
)


def run(args: list[str], **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run(args, check=True, **kwargs)


class OneFileServer:
    def __init__(self, media: Path, bind_ip: str) -> None:
        self.media = media
        self.path = "/ozma-nvenc-qualification.mp4"
        owner = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args) -> None:
                return

            def send_media(self, body: bool) -> None:
                if self.path != owner.path:
                    self.send_error(404)
                    return
                size = owner.media.stat().st_size
                start, end, status = 0, size - 1, 200
                header = self.headers.get("Range")
                if header:
                    try:
                        unit, interval = header.split("=", 1)
                        first, last = interval.split("-", 1)
                        if unit != "bytes":
                            raise ValueError
                        start = int(first or 0)
                        end = min(int(last), size - 1) if last else size - 1
                        if start < 0 or start >= size or end < start:
                            raise ValueError
                    except ValueError:
                        self.send_response(416)
                        self.send_header("Content-Range", f"bytes */{size}")
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        owner.statuses.append(416)
                        return
                    status = 206
                length = end - start + 1
                self.send_response(status)
                self.send_header("Content-Type", "video/mp4")
                self.send_header("Accept-Ranges", "bytes")
                self.send_header("Content-Length", str(length))
                if status == 206:
                    self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
                self.end_headers()
                owner.statuses.append(status)
                if not body:
                    return
                try:
                    with owner.media.open("rb") as source:
                        source.seek(start)
                        remaining = length
                        while remaining:
                            block = source.read(min(128 * 1024, remaining))
                            if not block:
                                break
                            self.wfile.write(block)
                            remaining -= len(block)
                            owner.bytes_sent += len(block)
                except (BrokenPipeError, ConnectionResetError):
                    return

            def do_HEAD(self) -> None:
                self.send_media(False)

            def do_GET(self) -> None:
                self.send_media(True)

        self.server = ThreadingHTTPServer((bind_ip, 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.path_url: str | None = None
        self.statuses: list[int] = []
        self.bytes_sent = 0

    def start(self, bind_ip: str) -> None:
        self.thread.start()
        self.path_url = f"http://{bind_ip}:{self.server.server_port}{self.path}"

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)


def kodi_position(router, player_id: int) -> float:
    value = asyncio_run(router._kodi(
        "Player.GetProperties", {"playerid": player_id, "properties": ["time"]},
    )).get("time") or {}
    return float(
        value.get("hours", 0) * 3600
        + value.get("minutes", 0) * 60
        + value.get("seconds", 0)
        + value.get("milliseconds", 0) / 1000
    )


def asyncio_run(awaitable):
    import asyncio
    return asyncio.run(awaitable)


def run_kodi_ssh(host: str, bastion: str, command: str, *, capture: bool = False) -> bytes:
    """Run a quoted, narrow command on Kodi through the configured SSH hop."""
    remote = shlex.join([
        "ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", f"matt@{host}",
        command,
    ])
    result = subprocess.run(
        ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", f"matt@{bastion}", remote],
        check=True, capture_output=True, timeout=20,
    )
    return result.stdout if capture else b""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--screenshot-bastion",
        default=os.environ.get("OZMA_KODI_SCREENSHOT_BASTION"),
        metavar="HOST",
        help="SSH hop for protected Kodi PNG capture (defaults to OZMA_KODI_SCREENSHOT_BASTION)",
    )
    args = parser.parse_args()
    credential_fixture = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if not credential_fixture.is_file() or credential_fixture.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Kodi qualification credentials must be in the mode-600 fixture")
    from dotenv import dotenv_values
    for key, value in dotenv_values(credential_fixture).items():
        if value is not None:
            os.environ.setdefault(key, value)
    required = ("OZMA_KODI_URL", "OZMA_KODI_USER", "OZMA_KODI_PASSWORD")
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("The private qualification fixture has no configured Kodi credentials.")

    from controller.media_router import MediaRouter, MediaRouterConfig

    config = MediaRouterConfig.from_env()
    if not config.kodi_enabled or not config.kodi_url:
        raise RuntimeError("Configured Kodi receiver is unavailable")
    router = MediaRouter(config)
    parsed = urlsplit(config.kodi_url)
    if not parsed.hostname:
        raise RuntimeError("Kodi receiver URL has no hostname")
    active = asyncio_run(router._kodi("Player.GetActivePlayers"))
    if active:
        raise RuntimeError("Kodi is already playing; refusing to replace the current item")

    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route_socket:
        route_socket.connect((parsed.hostname, parsed.port or 80))
        bind_ip = route_socket.getsockname()[0]

    EVIDENCE.mkdir(parents=True, exist_ok=True, mode=0o700)
    EVIDENCE.chmod(0o700)
    work = Path(tempfile.mkdtemp(prefix="ozma-nvenc-kodi-"))
    work.chmod(0o700)
    server: OneFileServer | None = None
    player_id: int | None = None
    own_url: str | None = None
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "pinned real-source GTX 1660 SUPER NVDEC/NVENC transcode to Kodi",
        "source_url": SAMPLE_URL,
        "source_bytes_expected": SAMPLE_BYTES,
        "source_sha256_expected": SAMPLE_SHA256,
        "gpu": {"index": int(GPU_INDEX), "uuid": GPU_UUID,
                "ordering": "CUDA_DEVICE_ORDER=PCI_BUS_ID"},
        "receiver": "configured Kodi receiver",
        "cleanup": {},
    }
    screenshot_bastion = args.screenshot_bastion
    screenshot_path_before: str | None = None
    screenshot_remote_dir: str | None = None
    screenshot_local_path = EVIDENCE / f"kodi-transcoded-frame-{RUN_STAMP}.png"
    try:
        if screenshot_bastion:
            if not re.fullmatch(r"[A-Za-z0-9.-]+", screenshot_bastion):
                raise RuntimeError("Kodi screenshot SSH host is invalid")
            parsed_host = parsed.hostname or ""
            if not re.fullmatch(r"[A-Za-z0-9.-]+", parsed_host):
                raise RuntimeError("Kodi receiver host is invalid for screenshot capture")
            screenshot_setting = asyncio_run(router._kodi(
                "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
            ))
            screenshot_path_before = str(screenshot_setting.get("value", ""))
            screenshot_remote_dir = f"/tmp/ozma-nvenc-frame-{secrets.token_hex(8)}"
            run_kodi_ssh(
                parsed_host, screenshot_bastion,
                f"mkdir -m 700 -p {shlex.quote(screenshot_remote_dir)}",
            )
            asyncio_run(router._kodi("Settings.SetSettingValue", {
                "setting": "debug.screenshotpath", "value": screenshot_remote_dir,
            }))
            configured = asyncio_run(router._kodi(
                "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
            )).get("value")
            if configured != screenshot_remote_dir:
                raise RuntimeError("Kodi screenshot path did not read back")
        source = work / "source.mp4"
        output = work / "transcoded.mp4"
        download_sample(source)
        source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
        if source.stat().st_size != SAMPLE_BYTES or source_hash != SAMPLE_SHA256:
            raise RuntimeError("Downloaded source does not match the pinned sample")

        listing = run(
            ["nvidia-smi", "--query-gpu=index,name,uuid,pci.bus_id", "--format=csv,noheader"],
            capture_output=True, text=True,
        ).stdout.strip().splitlines()
        gpu_rows = [line for line in listing if GPU_UUID in line]
        if len(gpu_rows) != 1 or not gpu_rows[0].startswith(
            f"{GPU_INDEX}, NVIDIA GeForce GTX 1660 SUPER,",
        ):
            raise RuntimeError("Configured GPU index no longer identifies the GTX 1660 SUPER")
        report["gpu"]["nvidia_smi"] = gpu_rows[0]
        report["ffmpeg_version"] = run(
            ["ffmpeg", "-version"], capture_output=True, text=True,
        ).stdout.splitlines()[0]

        ffmpeg_log = work / "ffmpeg.log"
        command = [
            "ffmpeg", "-hide_banner", "-y", "-loglevel", "verbose",
            "-hwaccel", "cuda", "-hwaccel_output_format", "cuda", "-re", "-stream_loop", "-1",
            "-i", str(source), "-t", str(QUALIFICATION_SECONDS), "-map", "0:v:0", "-map", "0:a:0?",
            "-vf", "hwdownload,format=nv12", "-c:v", "h264_nvenc", "-gpu", GPU_INDEX,
            "-preset", "p4", "-b:v", "2M", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart", str(output),
        ]
        with ffmpeg_log.open("wb") as log_file:
            process = subprocess.Popen(
                command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                stderr=log_file, env={**os.environ, "CUDA_DEVICE_ORDER": "PCI_BUS_ID"},
            )
            observed: set[str] = set()
            deadline = time.monotonic() + 45
            while process.poll() is None and time.monotonic() < deadline:
                result = subprocess.run(
                    ["nvidia-smi", "--query-compute-apps=pid,gpu_uuid", "--format=csv,noheader"],
                    capture_output=True, text=True, timeout=5,
                )
                if result.returncode == 0:
                    for row in result.stdout.splitlines():
                        fields = [field.strip() for field in row.split(",", 1)]
                        if len(fields) == 2 and fields[0] == str(process.pid):
                            observed.add(fields[1])
                time.sleep(0.2)
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
                raise RuntimeError("Bounded NVENC transcode exceeded 45 seconds")
        log_text = ffmpeg_log.read_text(errors="replace")
        if process.returncode != 0 or GPU_UUID not in observed or "h264_nvenc" not in log_text:
            raise RuntimeError("NVDEC/NVENC did not complete on the selected GTX 1660 SUPER")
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
        videos = [item for item in probe["streams"] if item.get("codec_type") == "video"]
        audios = [item for item in probe["streams"] if item.get("codec_type") == "audio"]
        if len(videos) != 1 or videos[0].get("codec_name") != "h264" or not audios:
            raise RuntimeError("Transcoded output failed H.264/AAC stream verification")
        report["output_probe"] = {
            "video": videos[0], "audio": audios[0],
            "duration_seconds": float(probe["format"]["duration"]),
        }

        server = OneFileServer(output, bind_ip)
        server.start(bind_ip)
        own_url = server.path_url
        report["receiver_version"] = asyncio_run(
            router._kodi("Application.GetProperties", {"properties": ["version"]}),
        ).get("version")
        open_reply = asyncio_run(router._kodi("Player.Open", {"item": {"file": own_url}}))
        if open_reply != "OK":
            raise RuntimeError("Kodi did not acknowledge the transcoded qualification item")

        deadline = time.monotonic() + 35
        last_position = -1.0
        advancing = False
        item_snapshot: dict = {}
        stream_details: dict = {}
        while time.monotonic() < deadline:
            players = asyncio_run(router._kodi("Player.GetActivePlayers"))
            if players:
                if len(players) != 1 or players[0].get("type") != "video":
                    raise RuntimeError("Kodi started an unexpected player; refusing to stop it")
                candidate_id = players[0]["playerid"]
                candidate = asyncio_run(router._kodi(
                    "Player.GetItem", {"playerid": candidate_id,
                                       "properties": ["file", "streamdetails", "title"]},
                )).get("item", {})
                player_id = candidate_id
                candidate_url = urlsplit(str(candidate.get("file", "")))
                expected_url = urlsplit(own_url)
                if (
                    candidate_url.scheme != expected_url.scheme
                    or candidate_url.netloc != expected_url.netloc
                    or candidate_url.path != expected_url.path
                ):
                    raise RuntimeError("Kodi is playing an unexpected item; refusing to stop it")
                item_snapshot = candidate
                stream_details = candidate.get("streamdetails", {})
                position = kodi_position(router, player_id)
                if position > last_position + 0.05:
                    advancing = True
                last_position = max(last_position, position)
                if advancing and position >= 3.0:
                    break
            time.sleep(0.25)
        if not advancing or player_id is None:
            raise RuntimeError("Kodi did not advance through the exact transcoded item")
        if not server.statuses or server.bytes_sent <= 0:
            raise RuntimeError("Kodi did not fetch the transcoded bytes from the temporary server")
        report["playback"] = {
            "open_acknowledged": True,
            "exact_item_readback": True,
            "advancing_position_seconds": round(last_position, 3),
            "receiver_item": {
                "label": item_snapshot.get("label"),
                "video": [
                    {key: row.get(key) for key in ("codec", "width", "height", "aspect")}
                    for row in stream_details.get("video", [])
                ],
                "audio": [
                    {key: row.get(key) for key in ("codec", "channels", "samplerate")}
                    for row in stream_details.get("audio", [])
                ],
            },
            "http_statuses": server.statuses,
            "bytes_served": server.bytes_sent,
        }
        if screenshot_bastion and screenshot_remote_dir:
            asyncio_run(router._kodi("GUI.ActivateWindow", {"window": "fullscreenvideo"}))
            gui_state = asyncio_run(router._kodi(
                "GUI.GetProperties", {"properties": ["currentwindow", "fullscreen"]},
            ))
            asyncio_run(router._kodi("Input.ExecuteAction", {"action": "screenshot"}))
            time.sleep(0.5)
            filenames = run_kodi_ssh(
                parsed.hostname or "", screenshot_bastion,
                f"find {shlex.quote(screenshot_remote_dir)} -maxdepth 1 -type f "
                "-name 'screenshot*.png' -printf '%f\\n' | head -1",
                capture=True,
            ).decode("ascii", "strict").strip()
            if not re.fullmatch(r"screenshot[0-9]+\.png", filenames):
                raise RuntimeError("Kodi did not save a physical screenshot")
            encoded = run_kodi_ssh(
                parsed.hostname or "", screenshot_bastion,
                f"base64 -w0 {shlex.quote(screenshot_remote_dir + '/' + filenames)}",
                capture=True,
            )
            frame = base64.b64decode(encoded, validate=True)
            if not frame.startswith(bytes((137, 80, 78, 71, 13, 10, 26, 10))) or len(frame) < 1024:
                raise RuntimeError("Kodi screenshot is not a valid PNG frame")
            screenshot_local_path.write_bytes(frame)
            screenshot_local_path.chmod(0o600)
            report["playback"]["physical_frame_capture"] = {
                "file": screenshot_local_path.name,
                "sha256": hashlib.sha256(frame).hexdigest(),
                "width": int.from_bytes(frame[16:20], "big"),
                "height": int.from_bytes(frame[20:24], "big"),
                "bytes": len(frame),
                "gui_state": gui_state,
            }
    finally:
        if player_id is not None and own_url:
            try:
                players = asyncio_run(router._kodi("Player.GetActivePlayers"))
                for player in players:
                    if player.get("playerid") == player_id and player.get("type") == "video":
                        item = asyncio_run(router._kodi(
                            "Player.GetItem", {"playerid": player_id, "properties": ["file"]},
                        )).get("item", {})
                        current = urlsplit(str(item.get("file", "")))
                        expected = urlsplit(own_url)
                        if (current.netloc, current.path) == (expected.netloc, expected.path):
                            asyncio_run(router._kodi("Player.Stop", {"playerid": player_id}))
                            deadline = time.monotonic() + 5
                            while time.monotonic() < deadline:
                                active_after = asyncio_run(router._kodi("Player.GetActivePlayers"))
                                if not any(row.get("playerid") == player_id for row in active_after):
                                    break
                                time.sleep(0.1)
                            else:
                                raise RuntimeError("Kodi did not release the qualified item")
                            report["cleanup"]["stopped_own_item"] = True
                            report["cleanup"]["receiver_idle_after_stop"] = True
            except Exception:
                report["cleanup"]["stop_readback_failed"] = True
        if screenshot_path_before is not None:
            try:
                asyncio_run(router._kodi("Settings.SetSettingValue", {
                    "setting": "debug.screenshotpath", "value": screenshot_path_before,
                }))
                restored = asyncio_run(router._kodi(
                    "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
                )).get("value") == screenshot_path_before
                report["cleanup"]["screenshot_path_restored"] = restored
                if not restored:
                    report["cleanup"]["screenshot_restore_failed"] = True
            except Exception:
                report["cleanup"]["screenshot_restore_failed"] = True
        if screenshot_remote_dir and screenshot_bastion:
            try:
                run_kodi_ssh(
                    parsed.hostname or "", screenshot_bastion,
                    f"rm -rf {shlex.quote(screenshot_remote_dir)}",
                )
                report["cleanup"]["remote_screenshot_removed"] = True
            except Exception:
                report["cleanup"]["remote_screenshot_cleanup_failed"] = True
        if server is not None:
            server.close()
            report["cleanup"]["temporary_http_server_closed"] = True
        shutil.rmtree(work, ignore_errors=True)
        report["cleanup"]["temporary_source_and_transcode_removed"] = not work.exists()
        output_report = EVIDENCE / f"report-{RUN_STAMP}.json"
        output_report.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        output_report.chmod(0o600)
    print(f"Evidence: {EVIDENCE / f'report-{RUN_STAMP}.json'}")
    screenshot_cleanup_ok = (
        not screenshot_bastion
        or (
            report["cleanup"].get("screenshot_path_restored") is True
            and report["cleanup"].get("remote_screenshot_removed") is True
        )
    )
    if (
        not report.get("playback")
        or not report["cleanup"].get("temporary_source_and_transcode_removed")
        or not report["cleanup"].get("stopped_own_item")
        or not report["cleanup"].get("receiver_idle_after_stop")
        or not screenshot_cleanup_ok
    ):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
