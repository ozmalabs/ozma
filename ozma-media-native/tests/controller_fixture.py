#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Synthetic loopback production-controller fixture for native CLI tests.

This mirrors the fixture setup in ``scripts/qualify_media_intent.py``: an
FFmpeg-generated H.264/AAC clip is registered through the production
``ozma-local`` library scanner into a temporary SQLite media index, a
temporary named viewer authenticates through the real controller login
endpoint, and the real ``api.build_app`` controller is served on loopback
with uvicorn. Only temporary state is used and no live provider is contacted.

The controller stays alive until stdin reaches EOF. Connection details are
written to ``<work-dir>/fixture.json``; the bearer token is written separately
to a mode-0600 ``<work-dir>/viewer.token`` file.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "controller"))

from api import build_app  # noqa: E402
from auth import AuthConfig  # noqa: E402
from media_index import MediaIndex  # noqa: E402
from media_library import register_local_library  # noqa: E402
from scenarios import ScenarioManager  # noqa: E402
from state import AppState  # noqa: E402
from transport import IdentityKeyPair  # noqa: E402
from users import UserManager  # noqa: E402
import uvicorn  # noqa: E402

FIXTURE_TITLE = "Media Intent Fixture"
USERNAME = "qualification"
PASSWORD = "qualification-password"
PRINCIPAL_SCOPE = "qualification:native-viewer"


def api_request(origin: str, method: str, path: str, *, body: object | None = None):
    headers = {}
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(origin + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            raw = response.read()
            status = response.status
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = exc.code
    return status, json.loads(raw.decode("utf-8"))


def login_token(origin: str) -> str:
    status, payload = api_request(
        origin, "POST", "/api/v1/auth/token",
        body={"username": USERNAME, "password": PASSWORD},
    )
    token = payload.get("token") if isinstance(payload, dict) else None
    if status != 200 or not isinstance(token, str) or not token:
        raise SystemExit(f"Authenticated viewer login failed with HTTP {status}.")
    return token


def start_controller(app):
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen(128)
    port = listener.getsockname()[1]
    server = uvicorn.Server(uvicorn.Config(app, log_level="error", lifespan="off"))
    thread = threading.Thread(
        target=lambda: server.run(sockets=[listener]), daemon=True,
    )
    thread.start()
    deadline = time.monotonic() + 15
    while not server.started and time.monotonic() < deadline:
        time.sleep(0.05)
    if not server.started:
        listener.close()
        raise SystemExit("The controller did not start within 15 seconds.")
    return listener, server, thread, port


def stop_controller(listener, server, thread) -> None:
    server.should_exit = True
    thread.join(timeout=5)
    listener.close()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--work-dir", required=True)
    parser.add_argument("--duration", type=float, default=15.0)
    args = parser.parse_args()

    work = Path(args.work_dir).resolve()
    work.mkdir(mode=0o700, parents=True, exist_ok=True)
    work.chmod(0o700)
    source_root = work / "media"
    source_root.mkdir(mode=0o700, exist_ok=True)
    source_root.chmod(0o700)
    hls_root = work / "hls"
    hls_root.mkdir(mode=0o700, exist_ok=True)
    hls_root.chmod(0o700)
    source = source_root / f"{FIXTURE_TITLE}.mp4"

    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    if not ffmpeg or not ffprobe:
        raise SystemExit("FFmpeg and FFprobe are required.")
    subprocess.run([
        ffmpeg, "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
        "-t", str(args.duration), "-map", "0:v:0", "-map", "1:a:0",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "18",
        "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
        "-colorspace", "bt709", "-color_range", "tv",
        "-c:a", "aac", "-b:a", "96k", "-movflags", "+faststart",
        "-y", str(source),
    ], check=True, timeout=60, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    source.chmod(0o600)
    probe = json.loads(subprocess.run([
        ffprobe, "-v", "error", "-show_entries",
        "stream=codec_type,codec_name,width,height:format=duration",
        "-of", "json", str(source),
    ], check=True, capture_output=True, text=True).stdout)
    video = next(
        (s for s in probe.get("streams", []) if s.get("codec_type") == "video"), None,
    )
    duration = float(probe.get("format", {}).get("duration", 0))
    if (
        video is None or video.get("codec_name") != "h264"
        or int(video.get("width", 0)) != 640 or int(video.get("height", 0)) != 360
    ):
        raise SystemExit("Synthetic FFmpeg clip did not have the expected H.264 640x360 shape.")

    os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(source_root)])
    os.environ["OZMA_MEDIA_HLS_ROOT"] = str(hls_root)
    os.environ["OZMA_MEDIA_HLS_VIDEO_ENCODER"] = "libx264"
    os.environ.pop("OZMA_MEDIA_HLS_GPU_INDEX", None)
    os.environ.pop("OZMA_SEERR_API_KEY", None)

    index_path = work / "media-index.sqlite"
    index = MediaIndex(index_path)
    users = UserManager(work / "users.json")
    viewer = users.create_user(USERNAME, "Qualification Viewer", PASSWORD)
    register_local_library(index, PRINCIPAL_SCOPE, roots=(source_root,))
    offers = index.list_delivery_offers(PRINCIPAL_SCOPE)
    if len(offers) != 1:
        raise SystemExit(f"Expected one registered local offer, found {len(offers)}.")
    offer = offers[0]
    keypair = IdentityKeyPair.generate()
    state = AppState()
    app = build_app(
        state, ScenarioManager(work / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), user_manager=users, jwt_keypair=keypair,
    )
    app.state.media_catalog_runtime = (index, None, PRINCIPAL_SCOPE, viewer.id)
    app.state.media_index = index
    listener, server, thread, port = start_controller(app)
    origin = f"http://127.0.0.1:{port}"
    try:
        token = login_token(origin)
        token_path = work / "viewer.token"
        token_path.write_text(token + "\n", encoding="utf-8")
        token_path.chmod(0o600)
        fixture = {
            "base_url": origin,
            "token_file": str(token_path),
            "username": USERNAME,
            "principal_scope": PRINCIPAL_SCOPE,
            "title": FIXTURE_TITLE,
            "work_id": offer.work_id,
            "edition_id": offer.edition_id,
            "offer_id": offer.offer_id,
            "provider": offer.provider,
            "provider_item_id": offer.provider_item_id,
            "duration_seconds": duration,
            "width": offer.width,
            "height": offer.height,
            "pid": os.getpid(),
        }
        temp = work / "fixture.json.tmp"
        temp.write_text(json.dumps(fixture), encoding="utf-8")
        temp.chmod(0o600)
        os.replace(temp, work / "fixture.json")
        print("READY", flush=True)
        # Keep serving until the parent closes stdin (or dies).
        sys.stdin.readline()
    finally:
        stop_controller(listener, server, thread)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
