#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Play the real Sintel AV1 optimization candidate on the configured Kodi receiver."""

from __future__ import annotations

import asyncio
import argparse
import base64
from datetime import datetime
import json
import math
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import re
import secrets
import shlex
import socket
import shutil
import subprocess
import threading
import time
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[1]
import sys
sys.path.insert(0, str(ROOT))

from controller.media_router import MediaRouter, MediaRouterConfig


SOURCE = Path("/tmp/ozma-real-sintel-optimization-2026-12-15/published/sintel-trailer-av1.mp4")
SOURCE_SHA256 = "abb982d9f9b36d795009efdf1d1c0789ccb85c71bf7fb7ec83006d7a4926b4c4"
EVIDENCE_ROOT = Path.home() / ".config/ozma/media-qualification/evidence"
FILENAME = "Sintel-AV1-Qualification.mp4"
RUN_STAMP = datetime.now().astimezone().strftime("%Y%m%dT%H%M%S")


def sha256(path: Path) -> str:
    import hashlib

    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


class OneFileServer:
    """Serve one file only to the configured Kodi host, including byte ranges."""

    def __init__(self, media: Path, kodi_host: str, port: int) -> None:
        self.media = media
        self.kodi_ip = socket.gethostbyname(kodi_host)
        route = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            route.connect((self.kodi_ip, port))
            bind_ip = route.getsockname()[0]
        finally:
            route.close()
        self.path = "/sintel-av1-qualification/" + FILENAME
        self.requests = 0
        self.bytes_sent = 0
        self.statuses: list[int] = []
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, _format: str, *_args: object) -> None:
                return

            def _send_file(self, send_body: bool) -> None:
                if self.client_address[0] != owner.kodi_ip or self.path != owner.path:
                    self.send_error(404)
                    return
                size = owner.media.stat().st_size
                start, end, code = 0, size - 1, 200
                value = self.headers.get("Range")
                if value:
                    try:
                        unit, span = value.split("=", 1)
                        first, last = span.split("-", 1)
                        if unit != "bytes":
                            raise ValueError
                        start = int(first or 0)
                        end = min(int(last), size - 1) if last else size - 1
                        if start < 0 or start >= size or end < start:
                            raise ValueError
                    except ValueError:
                        self.send_error(416)
                        return
                    code = 206
                length = end - start + 1
                self.send_response(code)
                self.send_header("Content-Type", "video/mp4")
                self.send_header("Accept-Ranges", "bytes")
                self.send_header("Content-Length", str(length))
                if code == 206:
                    self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
                self.end_headers()
                owner.requests += 1
                owner.statuses.append(code)
                if not send_body:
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
                self._send_file(False)

            def do_GET(self) -> None:
                self._send_file(True)

        self.server = ThreadingHTTPServer((bind_ip, 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.url = f"http://{bind_ip}:{self.server.server_port}{self.path}"
        self.parsed_url = urlsplit(self.url)
        self.started = False

    def start(self) -> None:
        self.thread.start()
        self.started = True

    def close(self) -> None:
        if self.started:
            self.server.shutdown()
        self.server.server_close()
        if self.started:
            self.thread.join(timeout=5)

    def matches_item(self, item: dict) -> bool:
        current = urlsplit(str(item.get("file", "")).split("|", 1)[0])
        return (
            item.get("label") == FILENAME
            and current.scheme == self.parsed_url.scheme
            and current.hostname == self.parsed_url.hostname
            and current.path == self.parsed_url.path
        )


def run(awaitable):
    return asyncio.run(awaitable)


def player_position(router: MediaRouter, player_id: int) -> float:
    value = run(router._kodi(
        "Player.GetProperties", {"playerid": player_id, "properties": ["time"]},
    )).get("time") or {}
    return float(
        value.get("hours", 0) * 3600
        + value.get("minutes", 0) * 60
        + value.get("seconds", 0)
        + value.get("milliseconds", 0) / 1000
    )


def percentile95(values: list[float]) -> float:
    ordered = sorted(values)
    return round(ordered[max(0, math.ceil(0.95 * len(ordered)) - 1)], 1)


def compare_physical_frame_to_source(
    frame_path: Path, expected_position_seconds: float,
) -> dict[str, object]:
    from PIL import Image

    window_start = max(0.0, expected_position_seconds - 2.0)
    window_end = min(120.0, expected_position_seconds + 2.0)
    raw = subprocess.run([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-ss", str(window_start),
        "-i", str(SOURCE), "-t", str(window_end - window_start),
        "-vf", "fps=4,scale=320:180:flags=area", "-f", "rawvideo",
        "-pix_fmt", "rgb24", "pipe:1",
    ], check=True, capture_output=True, timeout=30).stdout
    frame_bytes = 320 * 180 * 3
    references = [
        Image.frombytes("RGB", (320, 180), raw[offset:offset + frame_bytes])
        for offset in range(0, len(raw) - frame_bytes + 1, frame_bytes)
    ]
    if not references:
        raise RuntimeError("FFmpeg produced no reference frames for Kodi screenshot comparison")
    observed = Image.open(frame_path).convert("RGB").resize(
        (320, 180), Image.Resampling.BOX,
    )
    observed_pixels = list(observed.getdata())
    observed_luma = sum(observed.convert("L").getdata()) / (320 * 180)
    comparisons = []
    for index, reference in enumerate(references):
        reference_pixels = list(reference.getdata())
        reference_luma = sum(reference.convert("L").getdata()) / (320 * 180)
        mae = sum(
            abs(actual[channel] - expected[channel])
            for actual, expected in zip(observed_pixels, reference_pixels)
            for channel in range(3)
        ) / (len(observed_pixels) * 3)
        comparisons.append((mae, window_start + index / 4, reference_luma))
    best_mae, best_timestamp, best_reference_luma = min(comparisons)
    return {
        "source_sha256": SOURCE_SHA256,
        "expected_position_seconds": round(expected_position_seconds, 3),
        "reference_window_seconds": [round(window_start, 3), round(window_end, 3)],
        "reference_frame_rate": 4,
        "frames_compared": len(references),
        "comparison_size": [320, 180],
        "downscale": "area for source; box for physical screenshot",
        "nearest_reference_timestamp_seconds": round(best_timestamp, 2),
        "mean_absolute_rgb_error": round(best_mae, 4),
        "observed_mean_luma": round(observed_luma, 3),
        "matched_reference_mean_luma": round(best_reference_luma, 3),
        "visible_picture_verified": (
            observed_luma >= 8 and best_reference_luma >= 8 and best_timestamp >= 0.5
        ),
    }


def run_kodi_ssh(host: str, bastion: str, command: str, *, capture: bool = False) -> bytes:
    remote = shlex.join([
        "ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", f"matt@{host}",
        command,
    ])
    result = subprocess.run(
        ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", f"matt@{bastion}", remote],
        check=True, capture_output=True, timeout=20,
    )
    return result.stdout if capture else b""


def capture_physical_frame(
    router: MediaRouter,
    host: str,
    bastion: str,
    remote_dir: str,
    evidence_dir: Path,
    sample_number: int,
    open_started: float,
    expected_position_seconds: float,
    label: str = "startup",
) -> dict[str, object]:
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    gui_state = run(router._kodi(
        "GUI.GetProperties", {"properties": ["currentwindow", "fullscreen"]},
    ))
    marker_command = (
        f"find {shlex.quote(remote_dir)} -maxdepth 1 -type f "
        "-name 'screenshot*.png' -printf '%T@ %f %s\\n' | sort -nr | head -1"
    )
    previous_marker = run_kodi_ssh(
        host, bastion, marker_command, capture=True,
    ).decode("ascii", "strict").strip()
    screenshot_request_started_ms = round((time.monotonic() - open_started) * 1000, 1)
    run(router._kodi("Input.ExecuteAction", {"action": "screenshot"}))
    screenshot_request_completed_ms = round((time.monotonic() - open_started) * 1000, 1)
    ready_marker: tuple[str, int] | None = None
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        marker = run_kodi_ssh(
            host, bastion, marker_command, capture=True,
        ).decode("ascii", "strict").strip()
        fields = marker.split(maxsplit=2)
        if len(fields) == 3 and re.fullmatch(r"screenshot[0-9]+\.png", fields[1]):
            size = int(fields[2])
            if marker != previous_marker and size >= 1024:
                time.sleep(0.1)
                stable = run_kodi_ssh(
                    host, bastion, marker_command, capture=True,
                ).decode("ascii", "strict").strip()
                if stable == marker:
                    ready_marker = (fields[1], size)
                    break
        time.sleep(0.05)
    if ready_marker is None:
        raise RuntimeError("Kodi did not finish writing a new physical screenshot")
    filenames, remote_size = ready_marker
    encoded = run_kodi_ssh(
        host, bastion,
        f"base64 -w0 {shlex.quote(remote_dir + '/' + filenames)}",
        capture=True,
    )
    frame = base64.b64decode(encoded, validate=True)
    captured_at_ms = round((time.monotonic() - open_started) * 1000, 1)
    if (
        not frame.startswith(b"\x89PNG\r\n\x1a\n")
        or len(frame) < 1024
        or len(frame) != remote_size
    ):
        raise RuntimeError("Kodi screenshot is incomplete or not a valid PNG frame")
    screenshot_path = evidence_dir / (
        f"kodi-physical-av1-{label}-{sample_number:02d}-{RUN_STAMP}.png"
    )
    screenshot_path.write_bytes(frame)
    screenshot_path.chmod(0o600)
    import hashlib
    return {
        "sample": sample_number,
        "file": str(screenshot_path),
        "sha256": hashlib.sha256(frame).hexdigest(),
        "width": int.from_bytes(frame[16:20], "big"),
        "height": int.from_bytes(frame[20:24], "big"),
        "bytes": len(frame),
        "screenshot_request_started_ms": screenshot_request_started_ms,
        "screenshot_request_completed_ms": screenshot_request_completed_ms,
        "capture_latency_ms": captured_at_ms,
        "gui_state": gui_state,
        "source_comparison": compare_physical_frame_to_source(
            screenshot_path, expected_position_seconds,
        ),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--screenshot-bastion", default=os.environ.get("OZMA_KODI_SCREENSHOT_BASTION"),
        metavar="HOST", help="SSH hop for protected Kodi frame capture",
    )
    parser.add_argument(
        "--startup-samples", type=int, default=5,
        help="number of open-to-position/frame samples (default: 5; minimum: 5)",
    )
    args = parser.parse_args()
    if args.startup_samples < 5:
        parser.error("--startup-samples must be at least 5")
    screenshot_bastion = args.screenshot_bastion
    required = ("OZMA_KODI_URL", "OZMA_KODI_USER", "OZMA_KODI_PASSWORD")
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private Kodi qualification credentials first.")
    fixture = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if fixture.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Credential fixture permissions are not 0600")
    if not SOURCE.is_file() or sha256(SOURCE) != SOURCE_SHA256:
        raise RuntimeError("The retained AV1 candidate is missing or has changed")
    ffprobe = shutil.which("ffprobe")
    if not ffprobe:
        raise SystemExit("FFprobe is required to verify the AV1 input")
    source_probe = json.loads(subprocess.run(
        [ffprobe, "-v", "error", "-show_streams", "-show_format", "-of", "json", str(SOURCE)],
        check=True, capture_output=True, text=True, timeout=10,
    ).stdout)
    source_video = next(row for row in source_probe["streams"] if row.get("codec_type") == "video")
    if (
        source_video.get("codec_name") != "av1"
        or (source_video.get("width"), source_video.get("height")) != (1920, 1080)
    ):
        raise RuntimeError("The served sample is not the pinned 1080p AV1 candidate")
    config = MediaRouterConfig.from_env()
    if not config.kodi_enabled or not config.kodi_url:
        raise RuntimeError("Configured Kodi receiver is unavailable")
    router = MediaRouter(config)
    parsed = urlsplit(config.kodi_url)
    if not parsed.hostname:
        raise RuntimeError("Configured Kodi receiver URL has no hostname")
    if screenshot_bastion and not re.fullmatch(r"[A-Za-z0-9.-]+", screenshot_bastion):
        raise RuntimeError("Kodi screenshot SSH host is invalid")
    active = run(router._kodi("Player.GetActivePlayers"))
    if active:
        raise RuntimeError("Kodi is active; refusing to interrupt existing playback")

    server = OneFileServer(SOURCE, parsed.hostname, parsed.port or 80)
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "real AV1 optimization candidate on physical Kodi receiver",
        "receiver": "configured lounge Kodi",
        "source_candidate_sha256": SOURCE_SHA256,
        "source_candidate_bytes": SOURCE.stat().st_size,
        "source_video_probe": {
            key: source_video.get(key) for key in ("codec_name", "profile", "width", "height", "level", "pix_fmt")
        },
        "cleanup": {},
    }
    qualified_player_id: int | None = None
    open_started: float | None = None
    first_position_advance_ms: float | None = None
    screenshot_path_before: str | None = None
    screenshot_remote_dir: str | None = None
    evidence_dir = EVIDENCE_ROOT / f"real-media-optimization-{report['date']}"
    startup_frames: list[dict[str, object]] = []
    try:
        server.start()
        report["receiver_version"] = run(
            router._kodi("Application.GetProperties", {"properties": ["version"]}),
        ).get("version")
        report["receiver_jsonrpc_version"] = run(router._kodi("JSONRPC.Version"))
        report["display"] = run(router._kodi(
            "XBMC.GetInfoLabels", {"labels": ["System.ScreenWidth", "System.ScreenHeight", "System.ScreenMode"]},
        ))
        if screenshot_bastion:
            screenshot_path_before = str(run(router._kodi(
                "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
            )).get("value", ""))
            screenshot_remote_dir = f"/tmp/ozma-av1-frame-{secrets.token_hex(8)}"
            run_kodi_ssh(
                parsed.hostname, screenshot_bastion,
                f"mkdir -m 700 -p {shlex.quote(screenshot_remote_dir)}",
            )
            run(router._kodi("Settings.SetSettingValue", {
                "setting": "debug.screenshotpath", "value": screenshot_remote_dir,
            }))
            configured = run(router._kodi(
                "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
            )).get("value")
            if configured != screenshot_remote_dir:
                raise RuntimeError("Kodi screenshot path did not read back")
        open_started = time.monotonic()
        report["open_reply"] = run(
            router._kodi("Player.Open", {"item": {"file": server.url}}),
        )
        if report["open_reply"] != "OK":
            raise RuntimeError("Kodi did not acknowledge opening the AV1 source")
        deadline = time.monotonic() + 40
        last_position: float | None = 0.0
        player_id: int | None = None
        item_snapshot: dict = {}
        properties: dict = {}
        advancing = False
        while time.monotonic() < deadline:
            players = run(router._kodi("Player.GetActivePlayers"))
            if players:
                if len(players) != 1 or players[0].get("type") != "video":
                    raise RuntimeError("Kodi started an unexpected player; refusing to stop it")
                player_id = players[0]["playerid"]
                item = run(router._kodi(
                    "Player.GetItem", {"playerid": player_id, "properties": ["file", "streamdetails"]},
                ))
                item_snapshot = item.get("item", {})
                if not server.matches_item(item_snapshot):
                    raise RuntimeError("Kodi opened a different source; refusing cleanup")
                # Remember the receiver's player identity as soon as the exact
                # qualification URL is confirmed. Kodi may later omit `file`
                # from Player.GetItem while the same player is still active.
                qualified_player_id = player_id
                properties = run(router._kodi(
                    "Player.GetProperties", {"playerid": player_id, "properties": ["time", "totaltime", "speed"]},
                ))
                value = properties.get("time") or {}
                position = float(value.get("hours", 0) * 3600 + value.get("minutes", 0) * 60 + value.get("seconds", 0))
                if last_position is not None and position > last_position:
                    advancing = True
                    if first_position_advance_ms is None:
                        assert open_started is not None
                        first_position_advance_ms = round((time.monotonic() - open_started) * 1000, 1)
                if screenshot_bastion and screenshot_remote_dir and position >= 1.0 and not startup_frames:
                    frame = capture_physical_frame(
                        router, parsed.hostname, screenshot_bastion,
                        screenshot_remote_dir, evidence_dir, 1,
                        open_started, player_position(router, player_id),
                    )
                    if frame["source_comparison"]["visible_picture_verified"]:
                        startup_frames.append(frame)
                last_position = position
                if position >= 5 and advancing:
                    break
            time.sleep(0.25)
        if player_id is None or last_position is None or last_position < 5 or not advancing:
            raise RuntimeError("Kodi did not decode and advance the AV1 source within 40 seconds")
        if screenshot_bastion and not startup_frames:
            raise RuntimeError("Kodi did not capture a visible source-matched startup frame")

        # Repeat the open to produce a reproducible
        # startup-position-readback distribution. Every stop is scoped to the
        # player ID whose item was matched to this run's one-file URL.
        startup_samples: list[float] = [first_position_advance_ms or 0.0]
        for _attempt in range(args.startup_samples - 1):
            active = run(router._kodi("Player.GetActivePlayers"))
            if len(active) != 1 or active[0].get("playerid") != qualified_player_id:
                raise RuntimeError("Kodi playback changed before the repeated startup sample")
            current_item = run(router._kodi(
                "Player.GetItem", {"playerid": qualified_player_id, "properties": ["file"]},
            )).get("item", {})
            if current_item.get("file") and not server.matches_item(current_item):
                raise RuntimeError("Kodi qualification player no longer refers to the pinned sample")
            run(router._kodi("Player.Stop", {"playerid": qualified_player_id}))
            stop_deadline = time.monotonic() + 5
            while time.monotonic() < stop_deadline:
                remaining = run(router._kodi("Player.GetActivePlayers"))
                if not remaining:
                    break
                if any(row.get("playerid") != qualified_player_id for row in remaining):
                    raise RuntimeError("An unrelated Kodi player became active during qualification")
                time.sleep(0.1)
            else:
                raise RuntimeError("Kodi did not stop the qualification player before restart")

            open_started = time.monotonic()
            reply = run(router._kodi("Player.Open", {"item": {"file": server.url}}))
            if reply != "OK":
                raise RuntimeError("Kodi did not acknowledge the repeated qualification open")
            deadline = time.monotonic() + 40
            sample_player_id: int | None = None
            previous_position = 0.0
            sample_ms: float | None = None
            sample_frame: dict[str, object] | None = None
            while time.monotonic() < deadline:
                candidate_frame: dict[str, object] | None = None
                active = run(router._kodi("Player.GetActivePlayers"))
                if active:
                    if len(active) != 1 or active[0].get("type") != "video":
                        raise RuntimeError("Kodi started an unexpected player during qualification")
                    sample_player_id = active[0]["playerid"]
                    opened_item = run(router._kodi(
                        "Player.GetItem", {"playerid": sample_player_id, "properties": ["file"]},
                    )).get("item", {})
                    if not server.matches_item(opened_item):
                        raise RuntimeError("Kodi opened a different source during repeated qualification")
                    qualified_player_id = sample_player_id
                    position = player_position(router, sample_player_id)
                    if position > previous_position:
                        if sample_ms is None:
                            sample_ms = round((time.monotonic() - open_started) * 1000, 1)
                        if (
                            screenshot_bastion and screenshot_remote_dir
                            and sample_frame is None and position >= 1.0
                        ):
                            candidate_frame = capture_physical_frame(
                                router, parsed.hostname, screenshot_bastion,
                                screenshot_remote_dir, evidence_dir,
                                len(startup_samples) + 1, open_started, position,
                            )
                    previous_position = position
                    if candidate_frame and candidate_frame["source_comparison"]["visible_picture_verified"]:
                        sample_frame = candidate_frame
                    if sample_ms is not None and (
                        not screenshot_bastion or sample_frame is not None
                    ):
                        break
                time.sleep(0.1)
            if sample_player_id is None or sample_ms is None or (
                screenshot_bastion and sample_frame is None
            ):
                raise RuntimeError("Kodi did not render a source-matched visible frame within 40 seconds")
            startup_samples.append(sample_ms)
            if sample_frame is not None:
                startup_frames.append(sample_frame)
            player_id = sample_player_id

        report["startup_position_readback"] = {
            "samples_ms": [round(value, 1) for value in startup_samples],
            "count": len(startup_samples),
            "p95_ms": percentile95(startup_samples),
            "event": "open acknowledgement to advancing Kodi position readback; not first rendered frame",
        }
        if startup_frames:
            request_start_latencies = [
                float(row["screenshot_request_started_ms"]) for row in startup_frames
            ]
            request_completion_latencies = [
                float(row["screenshot_request_completed_ms"]) for row in startup_frames
            ]
            report["startup_rendered_frame_capture"] = {
                "samples": startup_frames,
                "count": len(request_completion_latencies),
                "request_start_p95_ms": percentile95(request_start_latencies),
                "request_completion_p95_ms": percentile95(request_completion_latencies),
                "event": "Player.Open acknowledgement to Kodi screenshot action request start/completion",
                "interpretation": "the actual capture occurs within this request interval; frame transfer occurs afterward",
            }
        report["player_item"] = {
            "label": item_snapshot.get("label"), "type": item_snapshot.get("type"),
            "file_matches_exact_source": True,
            "streamdetails": item_snapshot.get("streamdetails"),
        }
        report["receiver_codec_readback"] = "Kodi file playback items did not expose streamdetails; source codec is independently pinned by ffprobe."
        report["playback_position_seconds"] = round(last_position, 2)
        report["player_speed"] = properties.get("speed")
        report["open_to_position_advance_ms"] = first_position_advance_ms

        # Measure repeated receiver position readbacks after absolute seeks.
        # This is a seek-to-timestamp proxy; it does not prove the first
        # correctly rendered frame at that timestamp.
        seek_targets = [10, 18, 26, 34, 42]
        seek_samples: list[dict[str, float | int]] = []
        seek_frame_samples: list[dict[str, object]] = []
        seek_frame_attempts: list[dict[str, object]] = []
        report["seek_rendered_frame_attempts"] = seek_frame_attempts
        seek_frame_capture_number = 0
        for target in seek_targets:
            requested_at = time.monotonic()
            run(router._kodi("Player.Seek", {
                "playerid": player_id,
                "value": {"time": {"hours": 0, "minutes": 0, "seconds": target}},
            }))
            deadline = time.monotonic() + 5
            observed_position = player_position(router, player_id)
            while time.monotonic() < deadline and observed_position < target - 1:
                time.sleep(0.05)
                observed_position = player_position(router, player_id)
            if observed_position < target - 1 or observed_position > target + 2:
                raise RuntimeError(f"Kodi seek position did not reach {target}s: {observed_position:.2f}s")
            seek_samples.append({
                "target_seconds": target,
                "readback_seconds": round(observed_position, 2),
                "position_readback_latency_ms": round((time.monotonic() - requested_at) * 1000, 1),
            })
            if screenshot_bastion and screenshot_remote_dir:
                attempts: list[dict[str, object]] = []
                frame: dict[str, object] | None = None
                comparison: dict[str, object] | None = None
                source_time_error = float("inf")
                # Kodi displays a seek HUD over the video for a short period.
                # Capture repeatedly until the real picture is unobscured;
                # keep each attempt and its timing so the accepted seek-frame
                # latency remains an observed upper bound from Player.Seek.
                capture_deadline = time.monotonic() + 8
                while time.monotonic() < capture_deadline:
                    seek_frame_capture_number += 1
                    current_position = player_position(router, player_id)
                    candidate = capture_physical_frame(
                        router, parsed.hostname, screenshot_bastion,
                        screenshot_remote_dir, evidence_dir,
                        seek_frame_capture_number, requested_at, current_position,
                        label="seek",
                    )
                    candidate_comparison = candidate["source_comparison"]
                    candidate_time_error = abs(
                        float(candidate_comparison["nearest_reference_timestamp_seconds"])
                        - float(candidate_comparison["expected_position_seconds"])
                    )
                    matched = (
                        float(candidate_comparison["mean_absolute_rgb_error"]) <= 8.0
                        and candidate_time_error <= 2.0
                    )
                    attempt = {
                        "target_seconds": target,
                        "file": candidate["file"], "sha256": candidate["sha256"],
                        "capture_latency_ms": candidate["capture_latency_ms"],
                        "mean_absolute_rgb_error": candidate_comparison["mean_absolute_rgb_error"],
                        "source_time_error_seconds": round(candidate_time_error, 3),
                        "matched": matched,
                    }
                    attempts.append(attempt)
                    seek_frame_attempts.append(attempt)
                    if matched:
                        frame = candidate
                        comparison = candidate_comparison
                        source_time_error = candidate_time_error
                        break
                    time.sleep(0.4)
                if frame is None or comparison is None:
                    raise RuntimeError(
                        f"Kodi seek to {target}s did not show an unobscured source-matched "
                        f"frame within 8s; last attempt RGB error "
                        f"{attempts[-1]['mean_absolute_rgb_error']}, source-time error "
                        f"{attempts[-1]['source_time_error_seconds']:.2f}s"
                    )
                seek_frame_samples.append({
                    "target_seconds": target,
                    "readback_seconds": round(float(comparison["expected_position_seconds"]), 2),
                    "capture_attempts": attempts,
                    "failed_attempt_count": len(attempts) - 1,
                    **frame,
                })
                report["seek_rendered_frame_samples"] = seek_frame_samples
        latencies = [float(row["position_readback_latency_ms"]) for row in seek_samples]
        report["seek_position_readback"] = {
            "samples": seek_samples,
            "count": len(latencies),
            "p95_ms": percentile95(latencies),
        }
        if seek_frame_samples:
            seek_frame_request_starts = [
                float(row["screenshot_request_started_ms"]) for row in seek_frame_samples
            ]
            seek_frame_request_completions = [
                float(row["screenshot_request_completed_ms"]) for row in seek_frame_samples
            ]
            report["seek_rendered_frame_capture"] = {
                "samples": seek_frame_samples,
                "count": len(seek_frame_samples),
                "request_start_p95_ms": percentile95(seek_frame_request_starts),
                "request_completion_p95_ms": percentile95(seek_frame_request_completions),
                "event": "Player.Seek request to Kodi screenshot action for a visible source-matched frame",
                "interpretation": "upper bound on correctly rendered seek presentation; screenshot capture follows position polling",
                "match_limits": {
                    "mean_absolute_rgb_error_max": 8.0,
                    "source_timestamp_delta_seconds_max": 2.0,
                },
            }
        report["receiver_media_fetch"] = {
            "requests": server.requests, "bytes_sent": server.bytes_sent,
            "http_statuses": server.statuses,
        }
        if server.bytes_sent <= 0:
            raise RuntimeError("Kodi did not fetch media bytes from the one-file source")
    finally:
        cleanup: dict[str, object] = {}
        try:
            remaining = run(router._kodi("Player.GetActivePlayers"))
            deadline = time.monotonic() + 30
            observed: list[dict[str, object]] = []
            while remaining and time.monotonic() < deadline:
                for player in remaining:
                    item = run(router._kodi("Player.GetItem", {"playerid": player["playerid"]})).get("item", {})
                    observed.append({"label": item.get("label"), "file": item.get("file")})
                # Only stop the player this run opened and subsequently
                # matched to its one-file source. Kodi can return a null file
                # after playback starts, so URL matching alone is not stable.
                owned_player = next(
                    (player for player in remaining
                     if player.get("playerid") == qualified_player_id),
                    None,
                )
                if owned_player is None:
                    time.sleep(0.2)
                    remaining = run(router._kodi("Player.GetActivePlayers"))
                    continue
                owned_item = run(router._kodi(
                    "Player.GetItem", {"playerid": qualified_player_id},
                )).get("item", {})
                if owned_item.get("file") and not server.matches_item(owned_item):
                    raise RuntimeError("Qualification player identity now refers to a different source")
                run(router._kodi("Player.Stop", {"playerid": qualified_player_id}))
                time.sleep(0.2)
                remaining = run(router._kodi("Player.GetActivePlayers"))
            cleanup["receiver_active_players"] = len(remaining)
            cleanup["observed_items"] = observed[-8:]
            cleanup["source_server_stopped"] = True
            if remaining:
                raise RuntimeError("Kodi did not return to idle after AV1 qualification")
        finally:
            server.close()
            report["cleanup"] = cleanup
            evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
            if screenshot_path_before is not None:
                try:
                    run(router._kodi("Settings.SetSettingValue", {
                        "setting": "debug.screenshotpath", "value": screenshot_path_before,
                    }))
                    cleanup["screenshot_path_restored"] = run(router._kodi(
                        "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
                    )).get("value") == screenshot_path_before
                except Exception:
                    cleanup["screenshot_path_restored"] = False
            if screenshot_remote_dir and screenshot_bastion:
                try:
                    run_kodi_ssh(
                        parsed.hostname or "", screenshot_bastion,
                        f"rm -rf {shlex.quote(screenshot_remote_dir)}",
                    )
                    cleanup["remote_screenshot_removed"] = True
                except Exception:
                    cleanup["remote_screenshot_removed"] = False
            evidence = evidence_dir / f"kodi-physical-av1-playback-{RUN_STAMP}.json"
            report["protected_evidence"] = str(evidence)
            evidence.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
            evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    if report.get("cleanup", {}).get("receiver_active_players") != 0:
        raise SystemExit("Physical Kodi AV1 cleanup did not verify idle")
    if screenshot_bastion and (
        report.get("cleanup", {}).get("screenshot_path_restored") is not True
        or report.get("cleanup", {}).get("remote_screenshot_removed") is not True
    ):
        raise SystemExit("Kodi screenshot cleanup did not verify")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
