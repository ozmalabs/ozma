#!/usr/bin/env python3
"""Exercise the built native media UI and HLS.js playback in Chromium locally.

The fixture uses a real FFmpeg HLS package and a small authenticated HTTP
fixture server. `--pgs-image-subtitle` selects a pinned PGS track and compares
the Chromium-rendered caption region against a matched subtitle-free rendition.
It qualifies browser UI integration and decoding, not Jellyfin, catalog
accuracy, production authorization, or LAN performance.
"""

from __future__ import annotations

import argparse
import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import hashlib
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from threading import Thread
from urllib.parse import parse_qs, unquote, urlparse
import urllib.request

PGS_FIXTURE_URL = "https://samples.ffmpeg.org/sub/PGS/Girl_With_The_Dragon_Tattoo_2:23:56.mkv"
PGS_FIXTURE_SHA256 = "833c005bcf596fe2e89560d998edd3213943abe142dcb89bdd179bca95a10afd"

try:
    from playwright.sync_api import sync_playwright
except ImportError as exc:
    raise SystemExit("Install Python Playwright and its Chromium browser to run this qualification.") from exc

ROOT = Path(__file__).resolve().parents[1]
UI_ROOT = ROOT / "controller" / "static" / "ui"
if not (UI_ROOT / "index.html").is_file():
    raise SystemExit("Build controller/ui first with: npm --prefix controller/ui run build")
ffmpeg = shutil.which("ffmpeg")
if ffmpeg is None:
    raise SystemExit("FFmpeg is required.")
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument(
    "--pgs-image-subtitle", action="store_true",
    help="select a SHA-pinned PGS subtitle in Chromium instead of the generated text cue",
)
arguments = parser.parse_args()


def json_response(handler: BaseHTTPRequestHandler, status: int, value: object) -> None:
    body = json.dumps(value).encode()
    handler.send_response(status)
    handler.send_header("Content-Type", "application/json")
    handler.send_header("Content-Length", str(len(body)))
    handler.end_headers()
    handler.wfile.write(body)


with tempfile.TemporaryDirectory(prefix="ozma-native-browser-") as temporary:
    temp = Path(temporary)
    source = temp / ("source.mkv" if arguments.pgs_image_subtitle else "source.mp4")
    if arguments.pgs_image_subtitle:
        sample = temp / "pgs-source.mkv"
        digest = hashlib.sha256()
        downloaded_bytes = 0
        with urllib.request.urlopen(PGS_FIXTURE_URL, timeout=30) as response, sample.open("xb") as output:
            while block := response.read(64 * 1024):
                downloaded_bytes += len(block)
                if downloaded_bytes > 2 * 1024**2:
                    raise SystemExit("Pinned PGS fixture exceeded its download size bound.")
                digest.update(block)
                output.write(block)
        if digest.hexdigest() != PGS_FIXTURE_SHA256:
            raise SystemExit("Downloaded PGS fixture does not match its pinned SHA-256.")
        subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error", "-stream_loop", "-1",
            "-i", str(sample), "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", "8", "-map", "0:v:0", "-map", "1:a:0", "-map", "0:s:0",
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28",
            "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-colorspace", "bt709", "-color_range", "tv", "-c:a", "aac", "-b:a", "96k",
            "-c:s", "copy", "-metadata:s:a:0", "language=eng", "-y", str(source),
        ], check=True, timeout=90)
    else:
        subtitle_file = temp / "captions.srt"
        subtitle_file.write_text(
            "1\n00:00:00,500 --> 00:00:07,500\nBROWSER SUBTITLE FIXTURE\n", encoding="utf-8",
        )
        subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000",
            "-i", str(subtitle_file),
            "-t", "8", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28",
            "-map", "0:v:0", "-map", "1:a:0", "-map", "2:a:0", "-map", "3:s:0",
            "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-colorspace", "bt709", "-color_range", "tv", "-c:a", "aac", "-b:a", "96k",
            "-c:s", "mov_text",
            "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=jpn",
            "-y", str(source),
        ], check=True, timeout=60)

    sys.path.insert(0, str(ROOT))
    from controller.media_hls import package_hls_vod
    from controller.routing.probe import probe_local_file

    package_root = temp / "hls-root"
    package_root.mkdir(mode=0o700)
    presentation = probe_local_file(source)
    assert presentation.video is not None
    expected_video_width = presentation.video.width
    selected_audio = presentation.audio_tracks[0] if arguments.pgs_image_subtitle else presentation.audio_tracks[1]
    selected_subtitle = presentation.subtitle_tracks[0]
    assert selected_subtitle.stream_index is not None
    package = package_hls_vod(
        source, expected_source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
        source_revision="browser-qualification", staging_root=package_root,
        segment_seconds=2, maximum_variants=2, maximum_output_bytes=64 * 1024**2,
        minimum_free_bytes=0, timeout_seconds=60,
        audio_stream_index=selected_audio.stream_index,
        subtitle_stream_index=selected_subtitle.stream_index,
    )
    browser_pixel_references: dict[str, str] = {}
    if arguments.pgs_image_subtitle:
        baseline_package = package_hls_vod(
            source, expected_source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
            source_revision="browser-qualification-no-subtitle", staging_root=package_root,
            segment_seconds=2, maximum_variants=2, maximum_output_bytes=64 * 1024**2,
            minimum_free_bytes=0, timeout_seconds=60,
            audio_stream_index=selected_audio.stream_index,
        )
        for rendition in baseline_package.variants:
            width = round(expected_video_width * rendition.target_height / presentation.video.height)
            height = rendition.target_height
            crop_height = height // 2
            result = subprocess.run([
                ffmpeg, "-hide_banner", "-loglevel", "error", "-i", str(rendition.playlist),
                "-ss", "1.35", "-vf", f"crop={width}:{crop_height}:0:{height - crop_height}",
                "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1",
            ], check=True, capture_output=True, timeout=30)
            if len(result.stdout) != width * crop_height:
                raise SystemExit("Subtitle-free browser reference has unexpected frame geometry.")
            browser_pixel_references[str(width)] = base64.b64encode(result.stdout).decode("ascii")
    requests: list[tuple[str, str | None]] = []
    dropped_segment_paths: set[str] = set()
    lowest_variant = min(package.variants, key=lambda row: row.target_height)
    expected_dropped_segment = f"{lowest_variant.name}/segment_00003.ts"
    progress_posts: list[dict[str, object]] = []
    watchlist_writes: list[dict[str, object]] = []
    watchlist_entries: list[dict[str, object]] = []
    provider_progress: dict[str, object] = {
        "position_ms": 2_000, "duration_ms": 8_000, "watched": False,
        "source": "jellyfin", "source_revision": "jf-browser-r1",
    }
    progress_state: dict[str, dict[str, object] | None] = {"native": None}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            pass

        def _authorized(self) -> bool:
            authorization = self.headers.get("Authorization")
            requests.append((self.path, authorization))
            return authorization == "Bearer qualification-token"

        def do_GET(self) -> None:
            path = unquote(urlparse(self.path).path)
            if path == "/api/v1/users/me":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    json_response(self, 200, {
                        "id": "qualification-viewer", "username": "viewer",
                        "display_name": "Qualification Viewer", "role": "user",
                        "auth_enabled": True,
                    })
                return
            if path == "/api/v1/media/catalog/search":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    json_response(self, 200, {"items": [{
                        "title": "Browser Fixture", "media_type": "movie", "release_year": 2026,
                        "provider": "qualification", "freshness": "fresh",
                        "media_identity": {"work_id": "movie:tmdb:987654", "edition_id": "fixture:1"},
                    }]})
                return
            if path == "/api/v1/media/watchlist":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    json_response(self, 200, {"entries": watchlist_entries, "limit": 200, "offset": 0})
                return
            if path == "/api/v1/media/discovery/seerr":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    query = parse_qs(urlparse(self.path).query).get("q", [""])[0]
                    if not query:
                        json_response(self, 422, {"detail": "Search query is missing"})
                    else:
                        json_response(self, 200, {"provider": "seerr", "observed_at": "2026-12-13T00:00:00Z", "items": [{
                            "work_id": "movie:tmdb:987654", "title": "Unavailable Browser Fixture",
                            "release_year": 2026, "media_type": "movie", "availability": "not_checked",
                        }]})
                return
            if path == "/api/v1/media/offers/select":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    json_response(self, 200, {"readiness": "ready", "offer": {
                        "offer_id": "offer:browser-fixture", "video_codec": "h264",
                        "width": 640, "height": 360,
                        "edition_id": "edition:browser-fixture", "provider_item_id": "jf-browser",
                        "work_id": "movie:tmdb:987654",
                    }})
                return
            if path == "/api/v1/media/offers/offer:browser-fixture/tracks":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    json_response(self, 200, {"audio_tracks": [
                        {"stream_index": track.stream_index, "codec": track.codec,
                         "language": track.language, "channels": track.channels,
                         "channel_layout": track.channel_layout, "default": number == 0}
                        for number, track in enumerate(probe_local_file(source).audio_tracks)
                    ], "subtitle_tracks": [{
                        "stream_index": track.stream_index, "codec": track.codec,
                        "kind": track.kind, "language": track.language, "role": track.role,
                        "forced": track.forced, "hearing_impaired": track.hearing_impaired,
                        "hls_burn_in_supported": True, "hls_burn_in_reason": None,
                    } for track in probe_local_file(source).subtitle_tracks]})
                return
            if path == "/api/v1/media/progress":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    query = parse_qs(urlparse(self.path).query)
                    if query.get("provider_item_id") != ["jf-browser"]:
                        json_response(self, 422, {"detail": "Provider item identity is missing"})
                    else:
                        json_response(self, 200, {
                            "progress": progress_state["native"],
                            "provider_progress": provider_progress,
                        })
                return
            if path.startswith("/api/v1/media/hls/"):
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                    return
                relative = path.removeprefix("/api/v1/media/hls/")
                if relative == "master.m3u8":
                    target = package.master_playlist
                else:
                    target = package.root / relative
                if not target.is_file() or target.resolve().parent != package.root.resolve() and package.root.resolve() not in target.resolve().parents:
                    json_response(self, 404, {"detail": "Missing HLS fixture asset"})
                    return
                if relative == expected_dropped_segment and relative not in dropped_segment_paths:
                    dropped_segment_paths.add(relative)
                    try:
                        self.connection.shutdown(socket.SHUT_RDWR)
                    except OSError:
                        pass
                    self.connection.close()
                    return
                if target.name == "segment_00001.ts":
                    # Constrain one segment transfer so HLS.js receives a
                    # meaningful throughput drop while multiple levels remain.
                    time.sleep(8.0)
                body = target.read_bytes()
                content_type = "application/vnd.apple.mpegurl" if target.suffix == ".m3u8" else "video/mp2t"
                self.send_response(200)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if path.startswith("/ui/") or path == "/ui":
                relative = path.removeprefix("/ui/")
                target = (UI_ROOT / relative).resolve()
                if UI_ROOT.resolve() not in target.parents or not target.is_file():
                    target = UI_ROOT / "index.html"
                body = target.read_bytes()
                content_type = "text/html" if target.suffix == ".html" else "application/octet-stream"
                if target.suffix == ".js": content_type = "text/javascript"
                if target.suffix == ".css": content_type = "text/css"
                self.send_response(200)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            self.send_error(404)

        def do_POST(self) -> None:
            path = unquote(urlparse(self.path).path)
            if path == "/api/v1/auth/token":
                json_response(self, 200, {"token": "qualification-token", "expires_in": 3600})
                return
            if path == "/api/v1/media/watchlist":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                    return
                request_size = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(request_size)) if request_size else {}
                if body.get("work_id") != "movie:tmdb:987654":
                    json_response(self, 422, {"detail": "Unexpected stable work identity"})
                    return
                watchlist_writes.append(body)
                entry = {
                    "entry_id": "watch-browser-1", "work_id": body["work_id"],
                    "title": body["title"], "media_type": body["media_type"],
                    "created_at": "2026-12-13T00:00:00+00:00",
                }
                watchlist_entries[:] = [entry]
                json_response(self, 201, {"entry": entry, "created": True})
                return
            if path == "/api/v1/media/offers/offer:browser-fixture/hls":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                else:
                    request_size = int(self.headers.get("Content-Length", "0"))
                    body = json.loads(self.rfile.read(request_size)) if request_size else {}
                    if body.get("audio_stream_index") != package.audio_stream_index:
                        json_response(self, 422, {"detail": "Unexpected audio track selection"})
                        return
                    if body.get("subtitle_stream_index") != package.subtitle_stream_index:
                        json_response(self, 422, {"detail": "Unexpected subtitle track selection"})
                        return
                    json_response(self, 201, {
                        "session_id": "qualification-session", "master_url": "/api/v1/media/hls/master.m3u8",
                        "expires_at": "2099-01-01T00:00:00+00:00",
                        "audio_stream_index": package.audio_stream_index,
                        "audio_language": package.audio_language,
                        "subtitle_stream_index": package.subtitle_stream_index,
                        "subtitle_language": package.subtitle_language,
                        "subtitle_kind": package.subtitle_kind,
                        "variants": [{"name": row.name, "height": row.target_height} for row in package.variants],
                    })
                return
            if path == "/api/v1/media/progress":
                if not self._authorized():
                    json_response(self, 401, {"detail": "Authentication required"})
                    return
                request_size = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(request_size)) if request_size else {}
                if body.get("session_id") != "qualification-session":
                    json_response(self, 422, {"detail": "Unexpected progress session"})
                    return
                progress_posts.append(body)
                progress_state["native"] = {
                    "position_ms": body.get("position_ms", 0),
                    "duration_ms": body.get("duration_ms", 0),
                    "watched": bool(
                        body.get("duration_ms", 0)
                        and body.get("position_ms", 0) >= body.get("duration_ms", 1) * 0.9
                    ),
                }
                json_response(self, 200, {"progress": body})
                return
            self.send_error(404)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server_thread = Thread(target=server.serve_forever, daemon=True)
    server_thread.start()
    origin = f"http://127.0.0.1:{server.server_port}"
    chromium_path = os.environ.get("CHROMIUM_EXECUTABLE")
    if not chromium_path:
        candidates = list((Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux64/chrome"))
        if candidates:
            chromium_path = str(max(candidates, key=lambda path: int(path.parents[1].name.split("-")[-1])))

    try:
        with sync_playwright() as playwright:
            launch_options = {"headless": True, "args": [
                "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
                "--autoplay-policy=no-user-gesture-required",
            ]}
            if chromium_path:
                launch_options["executable_path"] = chromium_path
            browser = playwright.chromium.launch(**launch_options)
            page = browser.new_page()
            page_errors: list[str] = []
            aborted_progress_requests: list[str] = []
            hls_request_failures: list[tuple[str, str | None]] = []
            page.on("pageerror", lambda error: page_errors.append(str(error)))
            page.on("crash", lambda: page_errors.append("Chromium page crashed"))
            def record_request_failure(request: object) -> None:
                url = getattr(request, "url", "")
                failure = getattr(request, "failure", None)
                if "/api/v1/media/progress" in url and failure == "net::ERR_ABORTED":
                    aborted_progress_requests.append(url)
                    return
                if "/api/v1/media/hls/" in url:
                    hls_request_failures.append((url, failure))
                    return
                page_errors.append(f"request failed {url}: {failure}")
            page.on("requestfailed", record_request_failure)
            page.goto(f"{origin}/ui/login", wait_until="domcontentloaded")
            page.get_by_label("Password").fill("fixture")
            page.get_by_role("button", name="Sign in").click()
            page.get_by_role("link", name="Media").click()
            page.get_by_label("Search media").fill("Unavailable Browser Fixture")
            page.get_by_role("button", name="Search Seerr").click()
            seerr_results = page.get_by_role("region", name="Seerr results")
            try:
                seerr_results.get_by_text("Unavailable Browser Fixture", exact=False).wait_for(timeout=10_000)
            except Exception:
                print("Seerr search UI status:", page.get_by_role("status").all_text_contents())
                print("Seerr search requests:", [path for path, _ in requests if "discovery/seerr" in path])
                raise
            seerr_results.locator("li").filter(
                has_text="Unavailable Browser Fixture",
            ).get_by_role("button", name="Save", exact=True).click()
            page.get_by_text("Saved Unavailable Browser Fixture to your watchlist.").wait_for()
            assert watchlist_writes == [{
                "work_id": "movie:tmdb:987654", "title": "Unavailable Browser Fixture",
                "media_type": "movie",
            }]
            assert not any("/api/v1/media/hls/" in path for path, _ in requests), (
                "Saving an unavailable work unexpectedly started playback"
            )
            page.get_by_label("Search media").fill("Browser")
            page.get_by_role("button", name="Search catalog").click()
            page.get_by_text("Saved work found in this catalog").wait_for()
            page.get_by_role("button", name="Play").click()
            page.get_by_label("Audio track").select_option(str(selected_audio.stream_index))
            page.get_by_label("Subtitles (burned into video)").select_option(str(selected_subtitle.stream_index))
            page.evaluate("""() => {
              window.__ozmaMediaSeekEvents = [];
              window.__ozmaVideoHeightSamples = [];
              window.__ozmaVideoHeightSampler = setInterval(() => {
                const video = document.querySelector('video');
                if (!video?.videoHeight) return;
                const height = video.videoHeight;
                const last = window.__ozmaVideoHeightSamples.at(-1);
                if (last !== height) window.__ozmaVideoHeightSamples.push(height);
              }, 50);
              document.addEventListener('seeked', event => {
                if (event.target instanceof HTMLVideoElement) {
                  window.__ozmaMediaSeekEvents.push(event.target.currentTime);
                }
              }, true);
            }""")
            page.get_by_role("button", name="Start playback").click()
            page.wait_for_function(
                f"document.querySelector('video')?.videoWidth === {expected_video_width}",
                timeout=30_000,
            )
            page.wait_for_function(
                "window.__ozmaMediaSeekEvents?.some(position => position >= 1.8 && position <= 2.2)",
                timeout=15_000,
            )
            page.wait_for_function("document.querySelector('video')?.currentTime > 1", timeout=30_000)
            page.wait_for_function("document.querySelector('video')?.currentTime >= 2", timeout=30_000)
            browser_changed_pixels = None
            if arguments.pgs_image_subtitle:
                page.locator("video").evaluate("video => { video.currentTime = 1.35 }")
                page.wait_for_function("document.querySelector('video')?.currentTime >= 1.4", timeout=15_000)
                browser_changed_pixels = page.locator("video").evaluate("""(video, references) => {
                  const width = video.videoWidth;
                  const height = video.videoHeight;
                  const reference = references[String(width)];
                  if (!reference) throw new Error(`No subtitle-free reference for ${width}x${height}`);
                  const binary = atob(reference);
                  const expected = new Uint8Array(binary.length);
                  for (let i = 0; i < binary.length; i++) expected[i] = binary.charCodeAt(i);
                  const cropHeight = Math.floor(height / 2);
                  const canvas = document.createElement('canvas');
                  canvas.width = width;
                  canvas.height = cropHeight;
                  const context = canvas.getContext('2d', { willReadFrequently: true });
                  context.drawImage(video, 0, height - cropHeight, width, cropHeight,
                                    0, 0, width, cropHeight);
                  const pixels = context.getImageData(0, 0, width, cropHeight).data;
                  let changed = 0;
                  for (let pixel = 0; pixel < expected.length; pixel++) {
                    const offset = pixel * 4;
                    const gray = Math.round(0.299 * pixels[offset] + 0.587 * pixels[offset + 1]
                                            + 0.114 * pixels[offset + 2]);
                    if (Math.abs(gray - expected[pixel]) > 10) changed++;
                  }
                  return changed;
                }""", browser_pixel_references)
                assert browser_changed_pixels > 1_000, (
                    f"Chromium frame did not show the selected PGS subtitle: {browser_changed_pixels}"
                )
            page.wait_for_function(
                "document.querySelector('video')?.currentTime > 3",
                timeout=30_000,
            )
            page.locator("video").evaluate("video => { video.currentTime = 5 }")
            page.wait_for_function("document.querySelector('video')?.currentTime > 5.5", timeout=30_000)
            progress_posts.clear()
            with page.expect_response(
                lambda response: response.url.endswith("/api/v1/media/progress")
                and response.request.method == "POST",
                timeout=10_000,
            ) as pause_response:
                page.locator("video").evaluate("video => video.pause()")
            assert pause_response.value.status == 200
            assert progress_posts, "Pausing playback did not persist resume progress."
            assert progress_posts[-1]["position_ms"] >= 5_000
            progress_posts.clear()
            page.locator("video").evaluate("video => { video.currentTime += 0.25 }")
            with page.expect_response(
                lambda response: response.url.endswith("/api/v1/media/progress")
                and response.request.method == "POST",
                timeout=10_000,
            ) as pagehide_response:
                page.evaluate("window.dispatchEvent(new Event('pagehide'))")
            assert pagehide_response.value.status == 200
            assert progress_posts, "The pagehide lifecycle did not flush resume progress."
            assert progress_posts[-1]["position_ms"] >= 5_000
            assert progress_state["native"] is not None
            saved_position_ms = int(progress_state["native"]["position_ms"])
            first_playback_hls_paths = [
                path for path, _ in requests if "/api/v1/media/hls/" in path
            ]
            first_playback_rendered_heights = page.evaluate("""() => {
              clearInterval(window.__ozmaVideoHeightSampler);
              return window.__ozmaVideoHeightSamples;
            }""")
            page_errors.clear()
            # Reload clears the in-memory JWT. Reauthenticate and reopen the
            # same media item to exercise the durable server resume path.
            page.goto(f"{origin}/ui/login", wait_until="domcontentloaded")
            page.get_by_label("Password").fill("fixture")
            page.get_by_role("button", name="Sign in").click()
            page.get_by_role("link", name="Media").click()
            page.get_by_label("Search media").fill("Browser")
            page.get_by_role("button", name="Search catalog").click()
            page.get_by_role("button", name="Play").click()
            page.get_by_label("Audio track").select_option(str(selected_audio.stream_index))
            page.get_by_label("Subtitles (burned into video)").select_option(str(selected_subtitle.stream_index))
            page.evaluate("""() => {
              window.__ozmaMediaSeekEvents = [];
              document.addEventListener('seeked', event => {
                if (event.target instanceof HTMLVideoElement) {
                  window.__ozmaMediaSeekEvents.push(event.target.currentTime);
                }
              }, true);
            }""")
            page.get_by_role("button", name="Start playback").click()
            page.wait_for_function(
                f"window.__ozmaMediaSeekEvents?.some(position => Math.abs(position - {saved_position_ms / 1000}) < 0.35)",
                timeout=15_000,
            )
            page.wait_for_function(
                f"document.querySelector('video')?.currentTime >= {saved_position_ms / 1000}",
                timeout=30_000,
            )
            assert not page_errors, f"Browser restart errors: {page_errors}"
            state = page.locator("video").evaluate("video => ({width: video.videoWidth, height: video.videoHeight, time: video.currentTime})")
            assert not page_errors, f"Browser page errors: {page_errors}"
            media_requests = [row for row in requests if "/api/v1/media/hls/" in row[0]]
            assert media_requests, "The browser did not request the HLS manifest or segments."
            assert all(auth == "Bearer qualification-token" for _, auth in media_requests), "An HLS request omitted viewer authorization."
            dropped_url = f"/api/v1/media/hls/{expected_dropped_segment}"
            dropped_url_attempts = [path for path in first_playback_hls_paths if path == dropped_url]
            dropped_url_index = first_playback_hls_paths.index(dropped_url)
            fallback_segment_paths = [
                path for path in first_playback_hls_paths
                if path.endswith("/segment_00003.ts") and path != dropped_url
            ]
            assert dropped_segment_paths == {expected_dropped_segment}, (
                f"Expected one dropped HLS segment connection, got {dropped_segment_paths}"
            )
            assert len(dropped_url_attempts) == 1 and fallback_segment_paths, (
                "HLS.js did not recover the dropped segment from another rendition: "
                f"{first_playback_hls_paths}"
            )
            fallback_segment_index = first_playback_hls_paths.index(fallback_segment_paths[0])
            assert dropped_url_index < fallback_segment_index, (
                "The fallback rendition was not requested after the dropped segment: "
                f"{first_playback_hls_paths}"
            )
            assert any(url.endswith(dropped_url) for url, _ in hls_request_failures), (
                f"Browser did not observe the deliberate HLS connection drop: {hls_request_failures}"
            )
            print(f"Chromium: {browser.version}")
            print(f"Decoded browser video: {state['width']}x{state['height']} at {state['time']:.2f}s")
            print("Segmented seek: reached 5.5s")
            print("Seerr movie was saved by stable TMDB identity without playback, then rediscovered in the catalog")
            subtitle_description = "PGS image" if selected_subtitle.kind == "image" else "text"
            print(f"Browser selected the authorized {subtitle_description} subtitle track for HLS burn-in")
            if browser_changed_pixels is not None:
                print(f"Chromium decoded caption-region pixels changed against subtitle-free rendition: {browser_changed_pixels}")
            print("Browser resumed from the stored position and persisted progress on pause/pagehide")
            print(f"Client restart resume: restored at or beyond {saved_position_ms / 1000:.2f}s")
            if aborted_progress_requests:
                print(f"Progress fetches canceled during teardown after checkpoint: {len(aborted_progress_requests)}")
            print(f"Authenticated HLS requests: {len(media_requests)}")
            print("HLS assets: " + ", ".join(path for path, _ in media_requests))
            print(
                f"Segment disconnect recovery: dropped {dropped_url}, then fetched "
                f"{fallback_segment_paths[0]} and resumed playback"
            )
            media_levels = {
                path.split("/", 6)[5]
                for path, _ in media_requests
                if "/segment_" in path
            }
            assert len(media_levels) >= 2, f"Bandwidth constraint did not switch HLS levels: {media_levels}"
            highest_variant = max(package.variants, key=lambda row: row.target_height)
            lowest_variant = min(package.variants, key=lambda row: row.target_height)
            high_segment = f"/api/v1/media/hls/{highest_variant.name}/segment_00001.ts"
            low_playlist = f"/api/v1/media/hls/{lowest_variant.name}/index.m3u8"
            low_segment = f"/api/v1/media/hls/{lowest_variant.name}/segment_00002.ts"
            high_index = first_playback_hls_paths.index(high_segment)
            low_playlist_index = first_playback_hls_paths.index(low_playlist)
            low_segment_index = first_playback_hls_paths.index(low_segment)
            assert low_playlist_index < low_segment_index and high_index < low_segment_index, (
                "The lower rendition segment was not requested after the delayed "
                f"high rendition segment: {first_playback_hls_paths}"
            )
            assert lowest_variant.target_height in first_playback_rendered_heights, (
                "The browser did not render the lower rendition during playback: "
                f"{first_playback_rendered_heights}"
            )
            assert any(
                height == highest_variant.target_height
                and lowest_variant.target_height in first_playback_rendered_heights[index + 1:]
                for index, height in enumerate(first_playback_rendered_heights)
            ), (
                "The lower rendition was not rendered after an observed highest-rendition "
                f"sample: {first_playback_rendered_heights}"
            )
            print(
                f"Bandwidth adaptation: {highest_variant.target_height}p to "
                f"{lowest_variant.target_height}p after the delayed high-level segment; "
                f"rendered heights {first_playback_rendered_heights}"
            )
            browser.close()
    finally:
        server.shutdown()
        server.server_close()
        server_thread.join(timeout=2)
