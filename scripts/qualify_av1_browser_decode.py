#!/usr/bin/env python3
"""Qualify one AV1 Main 8-bit MP4 in a cached Chromium build."""

from __future__ import annotations

import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import shutil
import subprocess
import threading
from urllib.parse import quote

from playwright.sync_api import sync_playwright


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("media", type=Path, help="published AV1/AAC MP4 candidate")
    parser.add_argument(
        "--browser", type=Path,
        help="Chromium executable; defaults to the newest cached Playwright Chromium",
    )
    args = parser.parse_args()
    media = args.media.resolve(strict=True)
    ffprobe = shutil.which("ffprobe")
    if not ffprobe:
        raise SystemExit("FFprobe is required.")
    probe = subprocess.run(
        [ffprobe, "-v", "error", "-show_streams", "-show_format", "-of", "json", str(media)],
        check=True, capture_output=True, text=True, timeout=10,
    )
    document = json.loads(probe.stdout)
    video = next((row for row in document["streams"] if row.get("codec_type") == "video"), None)
    audio = next((row for row in document["streams"] if row.get("codec_type") == "audio"), None)
    if not video or not audio or (
        video.get("codec_name"), video.get("profile"), video.get("level"), video.get("pix_fmt"),
        audio.get("codec_name"), audio.get("profile"),
    ) != ("av1", "Main", 8, "yuv420p", "aac", "LC"):
        raise SystemExit("The fixture must be AV1 Main, level 8, 8-bit 4:2:0 with AAC LC audio.")
    duration = float(document["format"].get("duration", "0"))
    if duration <= 2.5:
        raise SystemExit("The fixture must be longer than 2.5 seconds to qualify seek.")
    mime = 'video/mp4; codecs="av01.0.08M.08,mp4a.40.2"'

    browser = args.browser
    if browser is None:
        cached = list(Path.home().joinpath(".cache/ms-playwright").glob("chromium-*/chrome-linux64/chrome"))
        cached.sort(key=lambda path: int(re.search(r"chromium-(\d+)", str(path)).group(1)))
        if not cached:
            raise SystemExit("A cached Playwright Chromium executable is required.")
        browser = cached[-1]
    browser = browser.resolve(strict=True)
    version = subprocess.run([str(browser), "--version"], check=True, capture_output=True, text=True, timeout=5).stdout.strip()

    class QuietHandler(SimpleHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), partial(QuietHandler, directory=str(media.parent)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with sync_playwright() as playwright:
            instance = playwright.chromium.launch(
                executable_path=str(browser), headless=True, args=["--no-sandbox"],
            )
            try:
                page = instance.new_page()
                page.set_content('<video id="v" muted playsinline></video>')
                url = f"http://127.0.0.1:{server.server_port}/{quote(media.name)}"
                page.locator("#v").evaluate("(video, source) => { video.src = source; video.load() }", url)
                page.wait_for_function("document.querySelector('#v').readyState >= 2", timeout=15_000)
                capability = page.locator("#v").evaluate("(video, type) => video.canPlayType(type)", mime)
                if not capability:
                    raise SystemExit(f"Chromium rejected {mime}.")
                page.locator("#v").evaluate("video => video.play()")
                page.wait_for_function(
                    "document.querySelector('#v').getVideoPlaybackQuality().totalVideoFrames >= 20",
                    timeout=15_000,
                )
                page.locator("#v").evaluate("video => { video.currentTime = 2.2 }")
                page.wait_for_function(
                    "Math.abs(document.querySelector('#v').currentTime - 2.2) < 0.2"
                    " && document.querySelector('#v').getVideoPlaybackQuality().totalVideoFrames >= 30",
                    timeout=15_000,
                )
                result = page.locator("#v").evaluate("video => ({"
                    "width: video.videoWidth, height: video.videoHeight, currentTime: video.currentTime,"
                    "decodedFrames: video.getVideoPlaybackQuality().totalVideoFrames"
                    "})")
                if result["width"] != video["width"] or result["height"] != video["height"]:
                    raise SystemExit(f"Chromium decoded unexpected geometry: {result}.")
                print(f"Browser: {version}")
                print(f"Codec capability: {capability} ({mime})")
                print(f"Decoded playback after seek: {result}")
            finally:
                instance.close()
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
