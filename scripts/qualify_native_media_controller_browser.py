#!/usr/bin/env python3
"""Play provider-backed and native media fixtures through the real controller.

Authentication, catalog search, offer selection, track probing, HLS packaging,
progress, and manifest/segment delivery use production API handlers. The
direct-play fixture is a registered ``ozma-local`` item and runs after removing
the provider adapter from the runtime. This does not qualify live Jellyfin or
Seerr behavior, real media coverage, or a household network.
"""

from __future__ import annotations

import argparse
from dataclasses import replace
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import asyncio
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from urllib.parse import urljoin, urlsplit
import struct
import zlib

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "controller"))

try:
    from playwright.sync_api import sync_playwright
except ImportError as exc:
    raise SystemExit("Install Python Playwright and its Chromium browser to run this qualification.") from exc

from api import build_app
from auth import AuthConfig, create_jwt
from delivery_offers import DeliveryOffer, OfferEvidence, OfferEvidenceKind, OfferGrant, OfferReadiness
from media_identity import project_media_identity
from media_index import MediaIndex, ProviderMediaItem
from scenarios import ScenarioManager
from state import AppState
from transport import IdentityKeyPair
from users import UserManager
from controller.voice_terminal import JellyfinConfig, SeerrConfig, VoiceConfig
import uvicorn


def _png_chunk(kind: bytes, data: bytes) -> bytes:
    body = kind + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)


def _solid_png(width: int, height: int, rgb: tuple[int, int, int]) -> bytes:
    rows = b"".join(b"\0" + bytes(rgb) * width for _ in range(height))
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + _png_chunk(b"IDAT", zlib.compress(rows))
        + _png_chunk(b"IEND", b"")
    )


def _wait_for_enabled_button(page, name: str) -> None:
    page.wait_for_function(
        "name => Array.from(document.querySelectorAll('button')).some(button => "
        "button.innerText.trim() === name && !button.disabled)",
        arg=name, timeout=10_000,
    )


def qualify_direct_mp4_virtual_output(origin: str, content_path: str, token: str, work: Path) -> None:
    """Fetch authenticated controller MP4 delivery into mpv's virtual A/V outputs."""
    sink_name = "ozma_controller_virtual"
    module_id = subprocess.run(
        ["pactl", "load-module", "module-null-sink", f"sink_name={sink_name}",
         "sink_properties=device.description=OzmaControllerVirtual"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    if not any(line.split()[1:2] == [sink_name] for line in subprocess.run(
        ["pactl", "list", "short", "sinks"], check=True, capture_output=True, text=True,
    ).stdout.splitlines()):
        raise SystemExit("PipeWire/PulseAudio did not expose the controller playback sink.")

    socket_path = work / "direct-mpv.sock"
    frame_path = work / "direct-mpv-frame.png"
    audio_path = work / "direct-mpv-audio.raw"
    media_url = urljoin(origin + "/", content_path)

    class RangeForwarder(BaseHTTPRequestHandler):
        """Forward mpv requests slowly enough to force seeking outside read-ahead."""

        def do_GET(self):
            headers = {
                name: self.headers[name]
                for name in ("Authorization", "Range", "If-Range")
                if self.headers.get(name)
            }
            try:
                with urllib.request.urlopen(
                    urllib.request.Request(media_url, headers=headers), timeout=30,
                ) as upstream:
                    self.send_response(upstream.status)
                    for name in (
                        "Content-Type", "Content-Length", "Content-Range", "Accept-Ranges",
                        "ETag", "Cache-Control",
                    ):
                        if upstream.headers.get(name):
                            self.send_header(name, upstream.headers[name])
                    self.end_headers()
                    while block := upstream.read(64 * 1024):
                        self.wfile.write(block)
                        self.wfile.flush()
                        time.sleep(0.1)
            except (BrokenPipeError, ConnectionResetError, TimeoutError, OSError):
                pass

        def log_message(self, _format, *_args):
            pass

    proxy = ThreadingHTTPServer(("127.0.0.1", 0), RangeForwarder)
    proxy_thread = threading.Thread(target=proxy.serve_forever, daemon=True)
    proxy_thread.start()
    player_url = f"http://127.0.0.1:{proxy.server_port}/content"
    capture = subprocess.Popen(
        ["timeout", "10", "parec", f"--device={sink_name}.monitor", "--format=s16le",
         "--rate=48000", "--channels=2"],
        stdout=audio_path.open("wb"), stderr=subprocess.PIPE,
    )
    try:
        result = subprocess.run([
            "xvfb-run", "-a", "-s", "-screen 0 640x360x24", "sh", "-c",
            'mpv --no-config --cache=no --demuxer-max-bytes=1M --demuxer-max-back-bytes=0 '
            '--demuxer-readahead-secs=0 --demuxer-seekable-cache=no '
            '--stream-lavf-o=seekable=1,short_seek_size=0 '
            '--vo=x11 --ao=pulse --audio-device="pulse/' + sink_name +
            '" --really-quiet --no-terminal --input-ipc-server="$1" '
            '--http-header-fields="Authorization: Bearer $2" "$3" >/dev/null 2>&1 & '
            'player=$!; python3 "$6" "$1" 30 & controls=$!; '
            'python3 "$4" "$1" "$5" & capture=$!; '
            'wait "$controls"; controls_status=$?; '
            'if [ "$controls_status" -ne 0 ]; then kill "$player" "$capture" 2>/dev/null; '
            'wait "$player" 2>/dev/null; wait "$capture" 2>/dev/null; exit "$controls_status"; fi; '
            'wait "$capture"; capture_status=$?; '
            'wait "$player"; player_status=$?; '
            '[ "$controls_status" -eq 0 ] && [ "$capture_status" -eq 0 ] '
            '&& [ "$player_status" -eq 0 ]',
            "sh", str(socket_path), token, player_url,
            str(ROOT / "scripts" / "capture_mpv_avsync.py"), str(frame_path),
            str(ROOT / "scripts" / "qualify_mpv_seek_resume.py"),
        ], check=False, capture_output=True, text=True, timeout=60)
    finally:
        proxy.shutdown()
        proxy.server_close()
        proxy_thread.join(timeout=2)
        try:
            capture.wait(timeout=12)
        except subprocess.TimeoutExpired:
            capture.kill()
            capture.wait()
        subprocess.run(["pactl", "unload-module", module_id], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if result.returncode != 0:
        raise SystemExit(
            "Authenticated controller MP4 did not complete virtual playback: "
            f"{result.stderr.strip()} {result.stdout.strip()}"
        )
    if not frame_path.is_file() or frame_path.stat().st_size == 0:
        raise SystemExit("mpv did not capture a frame from controller-served MP4 playback.")
    pixels = subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(frame_path),
         "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"],
        check=True, capture_output=True,
    ).stdout
    if len(pixels) != 640 * 360 * 3 or len(set(pixels)) < 8:
        raise SystemExit("Controller MP4 virtual display frame was empty or not 640x360 video.")

    import math
    from array import array

    raw = audio_path.read_bytes()
    samples = array("h")
    samples.frombytes(raw[:len(raw) - len(raw) % 2])
    if len(samples) < 48_000 * 2:
        raise SystemExit("Controller playback virtual audio capture was too short.")
    rms = math.sqrt(sum(sample * sample for sample in samples) / len(samples))
    left = samples[::2]
    active = [index for index, sample in enumerate(left) if abs(sample) > 100]
    if not active:
        raise SystemExit("Controller playback virtual audio sink captured no signal.")
    first, last = active[0], active[-1]
    signal = left[first:last + 1]
    crossings = sum(1 for a, b in zip(signal, signal[1:]) if a <= 0 < b)
    frequency = crossings / (len(active) / 48_000)
    if rms < 100 or not 400 <= frequency <= 480:
        raise SystemExit(
            f"Controller playback audio did not match the first AAC tone: "
            f"RMS={rms:.1f}, frequency={frequency:.2f} Hz"
        )
    print(
        f"Authenticated controller MP4 played through mpv/Xvfb and virtual audio: "
        f"decoded frame=640x360, audio RMS={rms:.1f}, frequency={frequency:.2f} Hz"
    )
    print(result.stdout.strip())


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--prolonged-stall-seconds", type=int, default=12,
        help="delay one successful HLS segment by this many seconds (default: 12)",
    )
    args = parser.parse_args()
    if not 1 <= args.prolonged_stall_seconds <= 60:
        parser.error("--prolonged-stall-seconds must be between 1 and 60")
    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    if not ffmpeg or not ffprobe:
        raise SystemExit("FFmpeg and FFprobe are required.")
    for tool in ("mpv", "xvfb-run", "pactl", "parec", "timeout", "import"):
        if not shutil.which(tool):
            raise SystemExit(f"Required virtual-output tool is missing: {tool}")
    ui_index = ROOT / "controller" / "static" / "ui" / "index.html"
    if not ui_index.is_file():
        raise SystemExit("Build controller/ui first with: npm --prefix controller/ui run build")
    browser_candidates = sorted(
        (Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux64/chrome"),
    )
    if not browser_candidates:
        raise SystemExit("A cached Playwright Chromium executable is required.")

    previous_env = {
        name: os.environ.get(name)
        for name in (
            "OZMA_MEDIA_SOURCE_ROOTS", "OZMA_MEDIA_HLS_ROOT", "OZMA_SEERR_API_KEY",
            "OZMA_MEDIA_ARTWORK_ROOT",
        )
    }
    with tempfile.TemporaryDirectory(prefix="ozma-native-controller-browser-") as temporary:
        work = Path(temporary)
        source_root = work / "media"
        source_root.mkdir(mode=0o700)
        source = source_root / "controller-browser-fixture.mp4"
        direct_source = source_root / "controller-direct-fixture.mp4"
        native_subtitle_source = source_root / "controller-native-subtitle-fixture.mp4"
        subtitle = work / "captions.srt"
        subtitle.write_text(
            "1\n00:00:00,500 --> 00:00:59,500\nCONTROLLER API CAPTION\n", encoding="utf-8",
        )
        supplied_direct_media = os.environ.get("OZMA_BROWSER_DIRECT_MEDIA")
        if supplied_direct_media:
            supplied_path = Path(supplied_direct_media).expanduser().resolve(strict=True)
            probe = json.loads(subprocess.run([
                ffprobe, "-v", "error", "-show_entries",
                "stream=codec_type,codec_name,width,height", "-show_format", "-of", "json",
                str(supplied_path),
            ], check=True, capture_output=True, text=True).stdout)
            video = next((stream for stream in probe["streams"] if stream.get("codec_type") == "video"), None)
            audio = next((stream for stream in probe["streams"] if stream.get("codec_type") == "audio"), None)
            if (video is None or video.get("codec_name") not in {"av1", "h264"} or audio is None
                    or audio.get("codec_name") != "aac"):
                raise SystemExit("OZMA_BROWSER_DIRECT_MEDIA must contain AV1 or H.264 video and AAC audio.")
            direct_video_codec = str(video["codec_name"])
            direct_width, direct_height = int(video["width"]), int(video["height"])
            if float(probe["format"].get("duration", 0)) < 59:
                raise SystemExit("OZMA_BROWSER_DIRECT_MEDIA must be at least 59 seconds long.")
            shutil.copyfile(supplied_path, direct_source)
        else:
            direct_width, direct_height = 640, 360
            direct_video_codec = "av1"
        subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000",
            "-i", str(subtitle), "-t", "60",
            "-map", "0:v:0", "-map", "1:a:0", "-map", "2:a:0", "-map", "3:s:0",
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12",
            "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-colorspace", "bt709", "-color_range", "tv", "-c:a", "aac", "-b:a", "96k",
            "-c:s", "mov_text", "-metadata:s:a:0", "language=eng",
            "-metadata:s:a:1", "language=jpn", "-metadata:s:s:0", "language=eng",
            "-movflags", "+faststart", "-y", str(source),
        ], check=True, timeout=60)
        if not supplied_direct_media:
            subprocess.run([
                ffmpeg, "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-t", "30", "-map", "0:v:0", "-map", "1:a:0",
                "-c:v", "libsvtav1", "-preset", "10", "-crf", "25",
                "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
                "-colorspace", "bt709", "-color_range", "tv", "-c:a", "aac", "-b:a", "96k",
                "-movflags", "+faststart", "-y", str(direct_source),
            ], check=True, timeout=60)
            direct_video_codec = "av1"
        subprocess.run([
            ffmpeg, "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-i", str(subtitle), "-t", "60", "-map", "0:v:0", "-map", "1:a:0",
            "-map", "2:s:0", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12",
            "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-colorspace", "bt709", "-color_range", "tv", "-c:a", "aac", "-b:a", "96k",
            "-c:s", "mov_text", "-metadata:s:a:0", "language=eng",
            "-metadata:s:s:0", "language=eng", "-movflags", "+faststart",
            "-y", str(native_subtitle_source),
        ], check=True, timeout=60)

        content_sha = hashlib.sha256(source.read_bytes()).hexdigest()
        path_sha = hashlib.sha256(str(source.resolve()).encode()).hexdigest()
        direct_content_sha = hashlib.sha256(direct_source.read_bytes()).hexdigest()
        direct_path_sha = hashlib.sha256(str(direct_source.resolve()).encode()).hexdigest()
        native_subtitle_sha = hashlib.sha256(native_subtitle_source.read_bytes()).hexdigest()
        native_subtitle_path_sha = hashlib.sha256(
            str(native_subtitle_source.resolve()).encode(),
        ).hexdigest()
        principal_scope = "qualification:chromium-viewer"
        provider_item_id = "fixture:jellyfin-item"
        direct_provider_item_id = hashlib.sha256(
            f"0\0{direct_source.name}".encode(),
        ).hexdigest()
        native_subtitle_item_id = hashlib.sha256(
            f"0\0{native_subtitle_source.name}".encode(),
        ).hexdigest()
        media_identity = project_media_identity(
            "jellyfin", provider_item_id, "movie", {"tmdb": "987654"},
        )
        direct_media_identity = project_media_identity(
            "ozma-local", direct_provider_item_id, "movie", None,
        )
        native_subtitle_identity = project_media_identity(
            "ozma-local", native_subtitle_item_id, "movie", None,
        )
        assert media_identity is not None and direct_media_identity is not None
        assert native_subtitle_identity is not None
        work_id = media_identity["work_id"]
        edition_id = media_identity["edition_id"]
        direct_work_id = direct_media_identity["work_id"]
        direct_edition_id = direct_media_identity["edition_id"]
        native_subtitle_work_id = native_subtitle_identity["work_id"]
        native_subtitle_edition_id = native_subtitle_identity["edition_id"]
        observed_at = datetime.now(timezone.utc)
        index = MediaIndex(work / "media-index.sqlite")
        catalog_item_count = int(os.environ.get("OZMA_BROWSER_CATALOG_ITEMS", "51"))
        if not 51 <= catalog_item_count <= 100_000:
            raise SystemExit("OZMA_BROWSER_CATALOG_ITEMS must be between 51 and 100000.")
        catalog_number_width = max(3, len(str(catalog_item_count - 1)))
        identity_collision_number = catalog_item_count // 2 if catalog_item_count >= 100_000 else None
        identity_collision_title = (
            f"Browse Item {identity_collision_number:0{catalog_number_width}d}"
            if identity_collision_number is not None else None
        )
        browse_items = [
            ProviderMediaItem(
                provider="jellyfin", provider_item_id=f"fixture:browse-{number:03d}",
                principal_scope=principal_scope,
                title=f"Browse Item {number:0{catalog_number_width}d}",
                media_type="movie", source_revision="browse-r1",
                provider_ids={"tmdb": (
                    "987654" if number == identity_collision_number
                    else str(100_000 + number)
                )},
                raw_reference={"Id": f"fixture:browse-{number:03d}"},
            )
            for number in range(catalog_item_count)
        ]
        index.sync("jellyfin", principal_scope, [*browse_items,
            ProviderMediaItem(
                provider="jellyfin", provider_item_id=provider_item_id,
                principal_scope=principal_scope, title="Controller Browser Fixture",
                media_type="movie", source_revision="fixture-r1",
                provider_ids={"tmdb": "987654"}, raw_reference={
                    "Id": provider_item_id, "Overview": "Provider overview",
                    "Genres": ["Drama"], "CommunityRating": 7.2,
                },
            ),
            ProviderMediaItem(
                provider="jellyfin", provider_item_id=direct_provider_item_id,
                principal_scope=principal_scope, title="Migrated Controller Direct Fixture",
                media_type="movie", source_revision="direct-r1",
                provider_ids={"tmdb": "987656"},
                raw_reference={"Id": direct_provider_item_id},
            ),
        ], cursor="fixture-cursor", completed=True)
        index.sync("ozma-local", principal_scope, [
            ProviderMediaItem(
                provider="ozma-local", provider_item_id=direct_provider_item_id,
                principal_scope=principal_scope, title="Controller Direct Fixture",
                media_type="movie", source_revision=direct_content_sha,
                raw_reference={"root_index": 0, "relative_path": direct_source.name},
            ),
            ProviderMediaItem(
                provider="ozma-local", provider_item_id=native_subtitle_item_id,
                principal_scope=principal_scope, title="Native Subtitle Fixture",
                media_type="movie", source_revision=native_subtitle_sha,
                raw_reference={"root_index": 0, "relative_path": native_subtitle_source.name},
            ),
        ], cursor=None, completed=True, full_scan=True)
        evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback, source_revision="fixture-r1",
            observed_at=observed_at, reference="qualification:local-file",
            provider_item_id=provider_item_id, content_sha256=content_sha,
            destination_path_sha256=path_sha, video_codec="h264", width=640, height=360,
        )
        offer = DeliveryOffer(
            offer_id="offer:controller-browser-fixture", work_id=work_id,
            edition_id=edition_id, rendition_id="h264-360p",
            provider="jellyfin", provider_item_id=provider_item_id,
            principal_scope=principal_scope, source_revision="fixture-r1",
            readiness=OfferReadiness.ready, observed_at=observed_at,
            width=640, height=360, video_codec="h264",
            verified_readiness_evidence=evidence,
        )
        index.put_delivery_offer(offer)
        index.put_offer_grant(OfferGrant(
            grant_id="grant:controller-browser-fixture", offer_id=offer.offer_id,
            principal_scope=principal_scope, permissions=frozenset({"playback.read"}),
        ))
        direct_evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback, source_revision=direct_content_sha,
            observed_at=observed_at, reference="qualification:local-file",
            provider_item_id=direct_provider_item_id, content_sha256=direct_content_sha,
            destination_path_sha256=direct_path_sha, video_codec=direct_video_codec,
            width=direct_width, height=direct_height,
        )
        direct_offer = DeliveryOffer(
            offer_id="offer:controller-direct-fixture", work_id=direct_work_id,
            edition_id=direct_edition_id,
            rendition_id=f"{direct_video_codec}-aac-{direct_height}p",
            provider="ozma-local", provider_item_id=direct_provider_item_id,
            principal_scope=principal_scope, source_revision=direct_content_sha,
            readiness=OfferReadiness.ready, observed_at=observed_at,
            width=direct_width, height=direct_height, video_codec=direct_video_codec,
            verified_readiness_evidence=direct_evidence,
        )
        index.put_delivery_offer(direct_offer)
        index.put_offer_grant(OfferGrant(
            grant_id="grant:controller-direct-fixture", offer_id=direct_offer.offer_id,
            principal_scope=principal_scope, permissions=frozenset({"playback.read"}),
        ))
        native_subtitle_evidence = OfferEvidence(
            kind=OfferEvidenceKind.destination_readback, source_revision=native_subtitle_sha,
            observed_at=observed_at, reference="qualification:local-file",
            provider_item_id=native_subtitle_item_id, content_sha256=native_subtitle_sha,
            destination_path_sha256=native_subtitle_path_sha,
            video_codec="h264", width=640, height=360,
        )
        native_subtitle_offer = DeliveryOffer(
            offer_id="offer:controller-native-subtitle-fixture",
            work_id=native_subtitle_work_id, edition_id=native_subtitle_edition_id,
            rendition_id="h264-aac-movtext-360p", provider="ozma-local",
            provider_item_id=native_subtitle_item_id, principal_scope=principal_scope,
            source_revision=native_subtitle_sha, readiness=OfferReadiness.ready,
            observed_at=observed_at, width=640, height=360, video_codec="h264",
            verified_readiness_evidence=native_subtitle_evidence,
        )
        index.put_delivery_offer(native_subtitle_offer)
        index.put_offer_grant(OfferGrant(
            grant_id="grant:controller-native-subtitle-fixture",
            offer_id=native_subtitle_offer.offer_id, principal_scope=principal_scope,
            permissions=frozenset({"playback.read"}),
        ))

        seerr_calls: list[str] = []

        class SeerrFixtureHandler(BaseHTTPRequestHandler):
            def log_message(self, _format: str, *_args: object) -> None:
                pass

            def do_GET(self) -> None:
                seerr_calls.append(self.path)
                if self.headers.get("X-Api-Key") != "qualification-seerr-token":
                    self.send_error(401)
                    return
                if not self.path.startswith("/api/v1/search?"):
                    self.send_error(404)
                    return
                body = json.dumps({"results": [{
                    "mediaType": "movie", "id": 987655,
                    "title": "Unavailable Controller Fixture", "releaseDate": "2026-09-18",
                }]}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        seerr_server = ThreadingHTTPServer(("127.0.0.1", 0), SeerrFixtureHandler)
        seerr_port = seerr_server.server_address[1]
        seerr_thread = threading.Thread(target=seerr_server.serve_forever, daemon=True)
        seerr_thread.start()
        os.environ["OZMA_SEERR_API_KEY"] = "qualification-seerr-token"

        class LocalFixtureAdapter:
            async def resolve_local_item_path(self, *, item_id: str, allowed_roots: tuple[Path, ...]) -> Path:
                if item_id not in {provider_item_id, direct_provider_item_id}:
                    raise ValueError("Unexpected item or source root.")
                if source_root.resolve() not in allowed_roots:
                    raise ValueError("Unexpected item or source root.")
                adopted_path = index.resolve_migration_adoption_path(
                    principal_scope, "jellyfin", item_id, allowed_roots=allowed_roots,
                )
                if adopted_path is None:
                    raise FileNotFoundError("The fixture item has no current migration adoption.")
                return adopted_path

        hls_root = work / "hls"
        hls_root.mkdir(mode=0o700)
        os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(source_root)])
        os.environ["OZMA_MEDIA_HLS_ROOT"] = str(hls_root)
        users = UserManager(work / "users.json")
        viewer = users.create_user("qualification", "Qualification Viewer", "qualification-password")
        artwork_root = work / "artwork"
        artwork_root.mkdir(mode=0o700)
        artwork_bytes = _solid_png(32, 32, (220, 40, 40))
        artwork_sha = hashlib.sha256(artwork_bytes).hexdigest()
        artwork_relative = f"{artwork_sha[:2]}/{artwork_sha}.png"
        artwork_file = artwork_root / artwork_relative
        artwork_file.parent.mkdir(mode=0o700)
        artwork_file.write_bytes(artwork_bytes)
        artwork_file.chmod(0o600)
        os.environ["OZMA_MEDIA_ARTWORK_ROOT"] = str(artwork_root)
        imported_items = [
            {
                "principal_scope": principal_scope,
                "provider_item_id": item.provider_item_id,
                "title": item.title,
                "media_type": item.media_type,
                "release_year": item.release_year,
                "provider_ids": item.provider_ids or {},
                "raw_reference": item.raw_reference,
                "source_revision": item.source_revision,
                "observed_at": item.observed_at,
            }
            for item in browse_items
        ]
        imported_items.extend([
            {
                "principal_scope": principal_scope, "provider_item_id": provider_item_id,
                "title": "Controller Browser Fixture", "media_type": "movie", "release_year": None,
                "provider_ids": {"tmdb": "987654"}, "raw_reference": {
                    "Id": provider_item_id, "Overview": "Provider overview",
                    "Genres": ["Drama"], "CommunityRating": 7.2,
                }, "source_revision": "fixture-r1", "observed_at": observed_at.isoformat(),
            },
            {
                "principal_scope": principal_scope, "provider_item_id": direct_provider_item_id,
                "title": "Migrated Controller Direct Fixture", "media_type": "movie", "release_year": None,
                "provider_ids": {"tmdb": "987656"},
                "raw_reference": {"Id": direct_provider_item_id},
                "source_revision": "direct-r1", "observed_at": observed_at.isoformat(),
            },
        ])
        adopted_assets = [
            {
                "principal_scope": principal_scope, "provider_item_id": provider_item_id,
                "root_id": "fixture-media", "relative_path": source.relative_to(source_root).as_posix(),
                "size_bytes": source.stat().st_size, "source_revision": "fixture-r1",
                "content_sha256": content_sha,
            },
            {
                "principal_scope": principal_scope, "provider_item_id": direct_provider_item_id,
                "root_id": "fixture-media", "relative_path": direct_source.relative_to(source_root).as_posix(),
                "size_bytes": direct_source.stat().st_size, "source_revision": "direct-r1",
                "content_sha256": direct_content_sha,
            },
        ]
        index.record_migration_import(
            "33333333-3333-4333-8333-333333333333", "b" * 64,
            [{
                "provider_user_id": "01234567-89ab-cdef-0123-456789abcdef",
                "ozma_user_id": viewer.id, "principal_scope": principal_scope,
            }], adopted_assets, imported_items,
            [{"principal_scope": principal_scope, "root_id": "fixture-media", "local_root": str(source_root)}],
            [], [{
                "principal_scope": principal_scope, "entity_type": "item",
                "entity_id": provider_item_id, "image_type": "Primary", "image_index": 0,
                "relative_path": artwork_relative, "content_type": "image/png",
                "size_bytes": len(artwork_bytes), "sha256": artwork_sha,
            }],
        )
        restored_index_path = MediaIndex.restore_backup(
            index.backup(work / "pre-controller-migration-snapshot.sqlite"),
            work / "clean-instance-media-index.sqlite",
        )
        index = MediaIndex(restored_index_path)
        artwork_tool = ROOT / "scripts" / "media_migration_artwork_store.py"
        artwork_backup = work / "artwork-backup"
        subprocess.run([
            sys.executable, str(artwork_tool), "backup", str(work / "media-index.sqlite"),
            str(artwork_root), str(artwork_backup),
        ], check=True, capture_output=True, text=True)
        if not artwork_backup.is_dir():
            raise SystemExit("Artwork backup command did not publish its destination directory.")
        recovered_host_root = work / "recovered-host"
        recovered_host_root.mkdir(mode=0o700)
        recovered_artwork_root = recovered_host_root / "artwork"
        artwork_restore = subprocess.run([
            sys.executable, str(artwork_tool), "restore", str(restored_index_path),
            str(artwork_backup), str(recovered_artwork_root),
        ], capture_output=True, text=True)
        if artwork_restore.returncode != 0:
            raise SystemExit(f"Recovered artwork restore failed: {artwork_restore.stderr.strip()}")
        shutil.rmtree(artwork_root)
        artwork_root = recovered_artwork_root
        os.environ["OZMA_MEDIA_ARTWORK_ROOT"] = str(artwork_root)
        for provider_item, expected_path, expected_hash in (
            (provider_item_id, source, content_sha),
            (direct_provider_item_id, direct_source, direct_content_sha),
        ):
            recovered_path = index.resolve_migration_adoption_path(
                principal_scope, "jellyfin", provider_item, allowed_roots=[source_root],
            )
            if (
                recovered_path != expected_path
                or hashlib.sha256(recovered_path.read_bytes()).hexdigest() != expected_hash
            ):
                raise SystemExit(
                    "Clean-index restore did not resolve an adopted fixture file with matching bytes."
                )
        original_source_root = source_root
        source_root = recovered_host_root / "media"
        source_root.mkdir(mode=0o700, parents=True)
        source = source_root / "controller-browser-fixture.mp4"
        direct_source = source_root / "controller-direct-fixture.mp4"
        native_subtitle_source = source_root / "controller-native-subtitle-fixture.mp4"
        shutil.copyfile(original_source_root / source.name, source)
        shutil.copyfile(original_source_root / direct_source.name, direct_source)
        shutil.copyfile(original_source_root / native_subtitle_source.name, native_subtitle_source)
        source.chmod(0o600)
        direct_source.chmod(0o600)
        native_subtitle_source.chmod(0o600)
        shutil.rmtree(original_source_root)
        index.rebind_migration_root(principal_scope, "fixture-media", source_root)
        os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(source_root)])
        for offer_value, recovered_path in (
            (offer, source), (direct_offer, direct_source),
            (native_subtitle_offer, native_subtitle_source),
        ):
            prior_evidence = offer_value.verified_readiness_evidence
            if prior_evidence is None:
                raise SystemExit("Recovered offer lost its destination readback evidence.")
            recovered_evidence = replace(
                prior_evidence,
                destination_path_sha256=hashlib.sha256(
                    str(recovered_path.resolve()).encode(),
                ).hexdigest(),
            )
            index.put_delivery_offer(replace(
                offer_value, verified_readiness_evidence=recovered_evidence,
            ))
        for provider_item, expected_path, expected_hash in (
            (provider_item_id, source, content_sha),
            (direct_provider_item_id, direct_source, direct_content_sha),
        ):
            recovered_path = index.resolve_migration_adoption_path(
                principal_scope, "jellyfin", provider_item, allowed_roots=[source_root],
            )
            if (
                recovered_path != expected_path
                or hashlib.sha256(recovered_path.read_bytes()).hexdigest() != expected_hash
            ):
                raise SystemExit("Recovered host did not resolve both relocated adopted files.")
        from media_delivery import configured_source_roots, open_verified_media_file
        from media_library import resolve_registered_local_path
        native_authorized = index.authorize_delivery_offer(principal_scope, direct_offer.offer_id)
        native_path = resolve_registered_local_path(
            index, principal_scope, direct_provider_item_id,
            configured_source_roots({"OZMA_MEDIA_SOURCE_ROOTS": json.dumps([str(source_root)])}),
        )
        native_subtitle_path = resolve_registered_local_path(
            index, principal_scope, native_subtitle_item_id,
            configured_source_roots({"OZMA_MEDIA_SOURCE_ROOTS": json.dumps([str(source_root)])}),
        )
        if native_authorized is None or native_path != direct_source:
            raise SystemExit("Restored native direct-play offer or root-relative path is unavailable.")
        native_offer, _native_grant = native_authorized
        native_fd, _native_size, native_sha, _native_identity = open_verified_media_file(
            native_path,
            expected_sha256=native_offer.verified_readiness_evidence.content_sha256,
            expected_path_sha256=native_offer.verified_readiness_evidence.destination_path_sha256,
        )
        os.close(native_fd)
        if native_sha != direct_content_sha:
            raise SystemExit("Restored native source did not match its published readback.")
        native_subtitle_authorized = index.authorize_delivery_offer(
            principal_scope, native_subtitle_offer.offer_id,
        )
        if native_subtitle_authorized is None or native_subtitle_path != native_subtitle_source:
            raise SystemExit("Restored native subtitle offer or root-relative path is unavailable.")
        native_subtitle_restored_offer, _native_subtitle_grant = native_subtitle_authorized
        native_subtitle_fd, _size, native_subtitle_actual_sha, _identity = open_verified_media_file(
            native_subtitle_path,
            expected_sha256=(
                native_subtitle_restored_offer.verified_readiness_evidence.content_sha256
            ),
            expected_path_sha256=(
                native_subtitle_restored_offer.verified_readiness_evidence.destination_path_sha256
            ),
        )
        os.close(native_subtitle_fd)
        if native_subtitle_actual_sha != native_subtitle_sha:
            raise SystemExit("Restored native subtitle source did not match its published readback.")
        print(
            "Restored the index and artwork into an isolated recovery root, rebound media paths "
            "after hash verification, and verified both relocated adopted files."
        )
        keypair = IdentityKeyPair.generate()
        state = AppState()
        app = build_app(
            state, ScenarioManager(work / "scenarios.json", state),
            auth_config=AuthConfig(enabled=True), user_manager=users, jwt_keypair=keypair,
        )
        app.state.media_catalog_runtime = (index, LocalFixtureAdapter(), principal_scope, viewer.id)
        app.state.media_index = index
        direct_delivery_requests: list[tuple[str | None, int]] = []

        async def observe_direct_delivery(request, call_next):
            response = await call_next(request)
            if request.url.path.endswith("/content"):
                direct_delivery_requests.append((request.headers.get("range"), response.status_code))
            return response

        app.middleware("http")(observe_direct_delivery)

        async def delay_direct_content(request, call_next):
            response = await call_next(request)
            if request.url.path.endswith("controller-direct-fixture/content"):
                original_iterator = response.body_iterator

                async def delayed_chunks():
                    async for chunk in original_iterator:
                        yield chunk
                        await asyncio.sleep(0.15)

                response.body_iterator = delayed_chunks()
            return response

        app.middleware("http")(delay_direct_content)

        voice_config = VoiceConfig(
            nemo_origin="http://127.0.0.1:9",
            jellyfin=JellyfinConfig(
                origin="http://127.0.0.1:8096", display_socket=work / "unused-mpv.sock",
                user_id=provider_item_id,
            ),
            seerr=SeerrConfig(origin=f"http://127.0.0.1:{seerr_port}", user_id=41),
            pending_movies=work / "pending-movies.sqlite",
        )
        app.state.movie_watch_runtime = (voice_config, viewer.id)

        def start_controller(controller_app):
            active_listener = socket.socket()
            active_listener.bind(("127.0.0.1", 0))
            active_listener.listen(128)
            active_port = active_listener.getsockname()[1]
            active_server = uvicorn.Server(uvicorn.Config(controller_app, log_level="error", lifespan="off"))
            active_thread = threading.Thread(
                target=lambda: active_server.run(sockets=[active_listener]), daemon=True,
            )
            active_thread.start()
            deadline = time.monotonic() + 15
            while not active_server.started and time.monotonic() < deadline:
                time.sleep(0.05)
            if not active_server.started:
                raise SystemExit("The controller did not start within 15 seconds.")
            return active_listener, active_server, active_thread, active_port

        def stop_controller(active_listener, active_server, active_thread):
            active_server.should_exit = True
            active_thread.join(timeout=5)
            active_listener.close()

        listener, server, server_thread, port = start_controller(app)
        origin = f"http://127.0.0.1:{port}"
        try:
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(
                    executable_path=str(browser_candidates[-1]), headless=True,
                    args=["--no-sandbox"],
                )
                try:
                    page = browser.new_page()
                    api_responses: list[tuple[str, int]] = []
                    page_errors: list[str] = []
                    auth_tokens: list[str] = []
                    hls_engine_requests: list[str] = []
                    page.on("pageerror", lambda error: page_errors.append(str(error)))
                    page.on("request", lambda request: hls_engine_requests.append(request.url)
                            if "/assets/hls-" in request.url and request.url.endswith(".js") else None)
                    page.on("response", lambda response: api_responses.append(
                        (urlsplit(response.url).path, response.status)
                    ) if "/api/v1/media/" in response.url else None)
                    page.on("response", lambda response: auth_tokens.append(
                        response.json().get("token", "")
                    ) if response.url.endswith("/api/v1/auth/token") and response.status == 200 else None)
                    page.goto(origin + "/ui/login", wait_until="domcontentloaded")
                    page.get_by_label("Username (optional)").fill("qualification")
                    page.get_by_label("Password").fill("qualification-password")
                    page.get_by_role("button", name="Sign in").click()
                    page.get_by_role("link", name="Media").click()
                    page.get_by_role("button", name="Browse catalog").click()
                    first_page_marker = f"Browse Item {0:0{catalog_number_width}d}"
                    page.get_by_text(first_page_marker, exact=True).wait_for(timeout=10_000)
                    page.get_by_role("button", name="Load more").click()
                    second_page_marker = f"Browse Item {50:0{catalog_number_width}d}"
                    page.get_by_text(second_page_marker, exact=True).wait_for(timeout=10_000)
                    last_catalog_item = f"Browse Item {catalog_item_count - 1:0{catalog_number_width}d}"
                    page.get_by_label("Search media").fill(last_catalog_item)
                    catalog_search_started = time.perf_counter()
                    with page.expect_response(
                        lambda response: "/api/v1/media/catalog/search?" in response.url,
                        timeout=15_000,
                    ) as large_catalog_search:
                        page.get_by_role("button", name="Search catalog").click()
                    large_catalog_response = large_catalog_search.value
                    catalog_search_api_ms = (time.perf_counter() - catalog_search_started) * 1000
                    large_catalog_payload = large_catalog_response.json()
                    if (
                        large_catalog_response.status != 200
                        or not any(item.get("title") == last_catalog_item
                                   for item in large_catalog_payload.get("items", []))
                    ):
                        raise SystemExit(
                            "The scoped catalog API did not return the final large-catalog item: "
                            f"status={large_catalog_response.status}, url={large_catalog_response.url}, "
                            f"count={len(large_catalog_payload.get('items', []))}, "
                            f"snapshot={large_catalog_payload.get('snapshot_revision')}, "
                            f"last_titles={[item.get('title') for item in large_catalog_payload.get('items', [])[-3:]]}"
                        )
                    page.get_by_text(last_catalog_item, exact=True).wait_for(timeout=10_000)
                    catalog_item_visible_ms = (time.perf_counter() - catalog_search_started) * 1000
                    print(
                        f"Chromium browsed and searched the viewer-scoped catalog with "
                        f"{catalog_item_count} synthetic items; the final item was found "
                        f"(API {catalog_search_api_ms:.1f} ms, visible {catalog_item_visible_ms:.1f} ms)."
                    )
                    page.get_by_label("Search media").fill("Unavailable Controller Fixture")
                    page.get_by_role("button", name="Search Seerr").click()
                    seerr_results = page.get_by_role("region", name="Seerr results")
                    seerr_results.get_by_text("Unavailable Controller Fixture", exact=False).wait_for(timeout=10_000)
                    seerr_results.locator("li").filter(
                        has_text="Unavailable Controller Fixture",
                    ).get_by_role("button", name="Save", exact=True).click()
                    page.get_by_text("Saved Unavailable Controller Fixture to your watchlist.").wait_for()
                    if any("/api/v1/media/hls/" in path for path, _status in api_responses):
                        raise SystemExit("Saving an unavailable work unexpectedly started playback.")
                    page.get_by_label("Search media").fill("Controller Browser Fixture")
                    page.get_by_role("button", name="Search catalog").click()
                    page.get_by_role("button", name="Play").wait_for(timeout=15_000)
                    page.wait_for_function(
                        """() => Array.from(document.images).some(image =>
                          image.alt === 'Controller Browser Fixture artwork'
                          && image.complete && image.naturalWidth === 32 && image.naturalHeight === 32)""",
                        timeout=10_000,
                    )
                    if not any(
                        "/api/v1/media/catalog/artwork/item/" in path
                        and path.endswith("/Primary/0") and status == 200
                        for path, status in api_responses
                    ):
                        raise SystemExit("Imported artwork did not load through the authenticated controller API.")
                    page.get_by_role("button", name="Edit metadata").click()
                    provider_facts = page.get_by_role("definition").filter(has_text="Provider overview")
                    provider_facts.wait_for(timeout=10_000)
                    page.get_by_label("Local overview correction").fill("Viewer corrected overview")
                    page.get_by_label("Local genres (one per line)").fill("Drama\nMystery")
                    page.get_by_role("button", name="Save local corrections").click()
                    page.get_by_text(
                        "Saved viewer-scoped local corrections for Controller Browser Fixture.",
                    ).wait_for(timeout=10_000)
                    corrected_item = index.get_catalog_item(
                        principal_scope, "jellyfin", provider_item_id,
                    )
                    if (
                        corrected_item is None
                        or corrected_item["metadata"]["Overview"] != "Viewer corrected overview"
                        or corrected_item["raw_reference"]["Overview"] != "Provider overview"
                        or corrected_item["metadata_overrides"].get("Genres") != ["Drama", "Mystery"]
                    ):
                        raise SystemExit("Metadata corrections overwrote provider facts or were not persisted.")
                    index.sync("jellyfin", principal_scope, [
                        *browse_items,
                        ProviderMediaItem(
                            provider="jellyfin", provider_item_id=provider_item_id,
                            principal_scope=principal_scope, title="Controller Browser Fixture",
                            media_type="movie", source_revision="fixture-r1",
                            provider_ids={"tmdb": "987654"}, raw_reference={
                                "Id": provider_item_id, "Overview": "Rescanned provider overview",
                                "Genres": ["Drama", "Thriller"], "CommunityRating": 7.4,
                            },
                        ),
                        ProviderMediaItem(
                            provider="jellyfin", provider_item_id=direct_provider_item_id,
                            principal_scope=principal_scope, title="Migrated Controller Direct Fixture",
                            media_type="movie", source_revision="direct-r1",
                            provider_ids={"tmdb": "987656"},
                            raw_reference={"Id": direct_provider_item_id},
                        ),
                    ], cursor="fixture-rescan", completed=True)
                    page.get_by_role("button", name="Reload provider facts").click()
                    page.get_by_text("Rescanned provider overview", exact=True).wait_for(timeout=10_000)
                    if page.get_by_label("Local overview correction").input_value() != "Viewer corrected overview":
                        raise SystemExit("Catalog rescan did not preserve the local correction in the UI.")
                    corrected_after_scan = index.get_catalog_item(
                        principal_scope, "jellyfin", provider_item_id,
                    )
                    if (
                        corrected_after_scan is None
                        or corrected_after_scan["raw_reference"]["Overview"] != "Rescanned provider overview"
                        or corrected_after_scan["metadata"]["Overview"] != "Viewer corrected overview"
                    ):
                        raise SystemExit("Catalog rescan did not preserve separate provider and local metadata.")
                    print("Media UI saved viewer-scoped metadata corrections; rescan updated provider facts and preserved local corrections.")
                    with page.expect_response(
                        lambda response: "/api/v1/media/offers/select?" in response.url,
                        timeout=15_000,
                    ) as selection_response:
                        page.get_by_role("button", name="Play").click()
                    selected_offer = selection_response.value.json()
                    direct_range = page.request.get(
                        origin + selected_offer["content_url"],
                        headers={
                            "Authorization": f"Bearer {auth_tokens[-1]}",
                            "Range": "bytes=0-1023",
                        },
                    )
                    if (
                        direct_range.status != 206 or len(direct_range.body()) != 1024
                        or direct_range.headers.get("content-range", "").split("/")[0] != "bytes 0-1023"
                        or direct_range.headers.get("accept-ranges") != "bytes"
                    ):
                        raise SystemExit(
                            "Authenticated direct-content range did not return the requested bytes: "
                            f"HTTP {direct_range.status}, headers={direct_range.headers}, "
                            f"body={direct_range.text()}"
                        )
                    source_size = source.stat().st_size
                    offset = min(1_048_576, source_size // 2)
                    range_end = offset + 1023
                    if offset <= 0 or range_end >= source_size:
                        raise SystemExit(
                            f"The generated source is too small for a nonzero byte range: {source_size} bytes"
                        )
                    offset_range = page.request.get(
                        origin + selected_offer["content_url"],
                        headers={
                            "Authorization": f"Bearer {auth_tokens[-1]}",
                            "Range": f"bytes={offset}-{range_end}",
                        },
                    )
                    if (
                        offset_range.status != 206 or len(offset_range.body()) != 1024
                        or offset_range.headers.get("content-range")
                        != f"bytes {offset}-{range_end}/{source_size}"
                    ):
                        raise SystemExit(
                            "Authenticated nonzero direct-content range was incorrect: "
                            f"HTTP {offset_range.status}, headers={offset_range.headers}"
                        )
                    print(
                        f"Authenticated nonzero byte range returned HTTP 206: "
                        f"bytes {offset}-{range_end}/{source_size}"
                    )
                    ticket_response = page.request.post(
                        origin + f"/api/v1/media/offers/{selected_offer['offer']['offer_id']}/content-ticket",
                        headers={
                            "Authorization": f"Bearer {create_jwt(keypair, ['read'], subject=viewer.id)}",
                        },
                    )
                    if ticket_response.status != 200:
                        raise SystemExit(
                            f"Direct-play content ticket failed: HTTP {ticket_response.status}"
                        )
                    ticket = ticket_response.json()
                    direct_url = origin + ticket["content_url"]
                    set_cookie = ticket_response.headers.get("set-cookie", "")
                    if (
                        f"Path={ticket['content_url']}" not in set_cookie
                        or "HttpOnly" not in set_cookie
                        or "SameSite=strict" not in set_cookie
                        or "Max-Age=300" not in set_cookie
                    ):
                        raise SystemExit(f"Direct-play ticket cookie attributes were unsafe: {set_cookie}")
                    cross_offer = page.request.get(
                        origin + "/api/v1/media/offers/offer%3Acontroller-direct-fixture/content",
                        headers={"Range": f"bytes={offset}-{range_end}"},
                    )
                    if cross_offer.status != 401:
                        raise SystemExit(
                            "The offer-scoped media cookie authorized another offer path: "
                            f"HTTP {cross_offer.status}"
                        )
                    cookie_range = page.request.get(
                        direct_url, headers={"Range": f"bytes={offset}-{range_end}"},
                    )
                    if (
                        cookie_range.status != 206 or len(cookie_range.body()) != 1024
                        or cookie_range.headers.get("content-range")
                        != f"bytes {offset}-{range_end}/{source_size}"
                    ):
                        raise SystemExit(
                            "Path-scoped content ticket did not authorize a byte range without "
                            f"a bearer header: HTTP {cookie_range.status}, headers={cookie_range.headers}"
                        )
                    browser_direct_start = len(direct_delivery_requests)
                    direct_video_result = page.evaluate("""async (url) => {
                      const video = document.createElement('video');
                      video.id = 'direct-range-video';
                      video.muted = true;
                      video.preload = 'metadata';
                      document.body.append(video);
                      const wait = (event) => new Promise((resolve, reject) => {
                        const timer = setTimeout(() => reject(new Error(`Timed out waiting for ${event}`)), 15000);
                        video.addEventListener(event, () => { clearTimeout(timer); resolve(); }, { once: true });
                        video.addEventListener('error', () => { clearTimeout(timer); reject(new Error(`Video failed: ${video.error?.code}`)); }, { once: true });
                      });
                      const metadata = wait('loadedmetadata');
                      video.src = url;
                      await metadata;
                      video.currentTime = 30;
                      await wait('seeked');
                      const frame = new Promise(resolve => video.requestVideoFrameCallback(resolve));
                      await video.play();
                      await frame;
                      const canvas = document.createElement('canvas');
                      canvas.width = video.videoWidth;
                      canvas.height = video.videoHeight;
                      canvas.getContext('2d').drawImage(video, 0, 0);
                      const pixel = canvas.getContext('2d').getImageData(320, 180, 1, 1).data;
                      const currentTime = video.currentTime;
                      video.pause();
                      video.remove();
                      return {duration: video.duration, currentTime, width: canvas.width,
                        height: canvas.height, centerPixel: [...pixel]};
                    }""", direct_url)
                    browser_direct_requests = direct_delivery_requests[browser_direct_start:]
                    browser_offset_ranges = [
                        (range_header, status)
                        for range_header, status in browser_direct_requests
                        if range_header and range_header.startswith("bytes=")
                        and range_header != "bytes=0-" and status == 206
                    ]
                    if (
                        direct_video_result["duration"] < 59.0
                        or not 29.9 <= direct_video_result["currentTime"] <= 30.5
                        or direct_video_result["width"] != 640
                        or direct_video_result["height"] != 360
                        or not browser_offset_ranges
                    ):
                        raise SystemExit(
                            "Browser direct-play seek did not decode the selected frame through a "
                            "nonzero authenticated byte range: "
                            f"result={direct_video_result}, requests={browser_direct_requests}"
                        )
                    print(
                        "Chromium direct-content playback sought to "
                        f"{direct_video_result['currentTime']:.2f}s and decoded "
                        f"{direct_video_result['width']}x{direct_video_result['height']} via "
                        f"{browser_offset_ranges}"
                    )
                    progress_response = page.request.post(
                        origin + "/api/v1/media/progress",
                        headers={
                            "Authorization": f"Bearer {auth_tokens[-1]}",
                            "Content-Type": "application/json",
                        },
                        data=json.dumps({
                            "offer_id": selected_offer["offer"]["offer_id"],
                            "position_ms": 30040,
                            "duration_ms": int(direct_video_result["duration"] * 1000),
                        }),
                    )
                    if progress_response.status != 200:
                        raise SystemExit(
                            "Direct-play offer progress failed: "
                            f"HTTP {progress_response.status}, {progress_response.text()}"
                        )
                    print("Direct-play progress persisted for the selected viewer and offer.")
                    previous_delivery_requests = len(direct_delivery_requests)
                    qualify_direct_mp4_virtual_output(
                        origin, selected_offer["content_url"], auth_tokens[-1], work,
                    )
                    player_requests = direct_delivery_requests[previous_delivery_requests:]
                    ranged_player_requests = [
                        observation for observation in player_requests if observation[0] is not None
                    ]
                    if not ranged_player_requests or not any(
                        status == 206 for _range, status in ranged_player_requests
                    ):
                        raise SystemExit(
                            "mpv playback did not issue a successful HTTP range request: "
                            f"{player_requests}"
                        )
                    print(
                        f"Controller observed mpv range request(s): {ranged_player_requests}"
                    )
                    page.get_by_label("Audio track").select_option("2")
                    page.get_by_label("Subtitles (burned into video)").select_option("3")
                    if hls_engine_requests:
                        raise SystemExit(
                            "Browsing, direct MP4 seeking, and mpv playback loaded the HLS engine: "
                            f"{hls_engine_requests}"
                        )
                    transient_hls = {
                        "session_id": None, "injected": {}, "segments": [],
                        "master_requests": [],
                    }
                    transient_failure_plan = {
                        "segment_00000.ts": "http-503",
                        "segment_00001.ts": "connection-reset",
                        "segment_00002.ts": "timed-out",
                        "segment_00003.ts": "prolonged-stall",
                    }
                    prolonged_stall_seconds = args.prolonged_stall_seconds
                    prolonged_stall_observed: dict[str, float] = {}

                    def transient_hls_failure(route) -> None:
                        path = urlsplit(route.request.url).path
                        session_id = transient_hls["session_id"]
                        path_parts = path.split("/")
                        if (
                            len(path_parts) >= 6
                            and path_parts[-1] == "master.m3u8"
                            and path_parts[1] == "api"
                            and path_parts[2:4] == ["v1", "media"]
                            and path_parts[4] == "hls"
                            and (session_id is None or path_parts[5] == session_id)
                        ):
                            if session_id is None:
                                transient_hls["session_id"] = path_parts[5]
                            transient_hls["master_requests"].append(path)
                            if "master.m3u8" not in transient_hls["injected"]:
                                transient_hls["injected"]["master.m3u8"] = "http-503"
                                route.fulfill(
                                    status=503, content_type="text/plain",
                                    headers={"Retry-After": "1"},
                                    body="qualification HLS package is preparing",
                                )
                                return
                            route.continue_()
                            return
                        if session_id and f"/api/v1/media/hls/{session_id}/" in path \
                                and "/segment_" in path:
                            transient_hls["segments"].append(path)
                            segment = path.rsplit("/", 1)[-1]
                            failure = transient_failure_plan.get(segment)
                            if failure and segment not in transient_hls["injected"]:
                                transient_hls["injected"][segment] = failure
                                if failure == "http-503":
                                    route.fulfill(
                                        status=503, content_type="text/plain",
                                        body="qualification transient segment failure",
                                    )
                                elif failure == "timed-out":
                                    route.abort("timedout")
                                elif failure == "prolonged-stall":
                                    started = time.monotonic()
                                    response = route.fetch(timeout=20_000)
                                    time.sleep(prolonged_stall_seconds)
                                    prolonged_stall_observed[segment] = time.monotonic() - started
                                    route.fulfill(response=response)
                                else:
                                    route.abort("connectionreset")
                                return
                        route.continue_()

                    page.route("**/api/v1/media/hls/**", transient_hls_failure)
                    with page.expect_request(
                        lambda request: "/assets/hls-" in request.url and request.url.endswith(".js"),
                        timeout=30_000,
                    ) as hls_bundle_request, page.expect_response(
                        lambda response: response.url.endswith("/hls")
                        and response.request.method == "POST",
                        timeout=45_000,
                    ) as hls_response:
                        page.get_by_role("button", name="Start playback").click()
                    if hls_bundle_request.value.failure:
                        raise SystemExit(
                            f"The dynamically imported HLS engine failed to load: "
                            f"{hls_bundle_request.value.failure}"
                        )
                    hls_engine_requests.append(hls_bundle_request.value.url)
                    print(
                        "Media browsing and direct MP4 did not fetch the HLS engine; "
                        f"HLS selection loaded {urlsplit(hls_bundle_request.value.url).path}"
                    )
                    hls_body = hls_response.value.json()
                    if (
                        hls_body.get("audio_stream_index") != 2
                        or hls_body.get("audio_language") != "jpn"
                        or hls_body.get("subtitle_stream_index") != 3
                        or hls_body.get("subtitle_language") != "eng"
                    ):
                        raise SystemExit(f"Selected track identity was not retained by the HLS API: {hls_body}")
                    transient_hls["session_id"] = hls_body["session_id"]
                    stored_session = index.get_hls_session(hls_body["session_id"], principal_scope)
                    if (
                        stored_session is None or stored_session.audio_language != "jpn"
                        or stored_session.subtitle_language != "eng"
                    ):
                        raise SystemExit("The durable HLS session did not retain the selected tracks.")
                    page.wait_for_function(
                        "document.querySelector('video')?.videoWidth === 640", timeout=45_000,
                    )
                    retry_deadline = time.monotonic() + 30
                    transient_statuses: dict[str, list[int]] = {}
                    transient_attempt_counts: dict[str, int] = {}
                    transient_playback_time = 0.0
                    while time.monotonic() < retry_deadline:
                        transient_statuses = {}
                        for response_path, status in api_responses:
                            basename = response_path.rsplit("/", 1)[-1]
                            if basename in transient_failure_plan:
                                transient_statuses.setdefault(basename, []).append(status)
                        transient_attempt_counts = {
                            segment: sum(
                                path.endswith(segment) for path in transient_hls["segments"]
                            )
                            for segment in transient_failure_plan
                        }
                        required_attempts = {
                            segment: (1 if failure == "prolonged-stall" else 2)
                            for segment, failure in transient_failure_plan.items()
                        }
                        transient_playback_time = page.locator("video").evaluate(
                            "video => video.currentTime",
                        )
                        if (
                            all(
                                transient_attempt_counts[segment] >= count
                                for segment, count in required_attempts.items()
                            )
                            and all(
                                200 in transient_statuses.get(segment, [])
                                for segment in transient_failure_plan
                            )
                            and transient_playback_time >= 7.5
                        ):
                            break
                        if "HLS playback stopped:" in page.locator("body").inner_text():
                            break
                        time.sleep(0.1)
                    page.unroute("**/api/v1/media/hls/**", transient_hls_failure)
                    master_statuses = [
                        status for response_path, status in api_responses
                        if response_path == f"/api/v1/media/hls/{hls_body['session_id']}/master.m3u8"
                    ]
                    if (
                        transient_hls["injected"] != {
                            **transient_failure_plan, "master.m3u8": "http-503",
                        }
                        or len(transient_hls["master_requests"]) < 2
                        or master_statuses[:2] != [503, 200]
                        or any(
                            transient_attempt_counts[segment] < count
                            for segment, count in required_attempts.items()
                        )
                        or any(
                            200 not in transient_statuses.get(segment, [])
                            for segment in transient_failure_plan
                        )
                        or transient_statuses.get("segment_00000.ts", []).count(503) != 1
                        or index.get_hls_session(hls_body["session_id"], principal_scope) is None
                        or "HLS playback stopped:" in page.locator("body").inner_text()
                        or prolonged_stall_observed.get("segment_00003.ts", 0)
                        < prolonged_stall_seconds
                        or transient_playback_time < 7.5
                    ):
                        raise SystemExit(
                            "HLS did not recover from transient errors and the prolonged segment stall: "
                            f"requests={transient_hls}, statuses={transient_statuses}, "
                            f"attempts={transient_attempt_counts}, "
                            f"stall={prolonged_stall_observed}, time={transient_playback_time:.2f}s"
                        )
                    print(
                        "Hls.js retried a preparing master playlist and recovered from "
                        "HTTP 503, connection reset, timeout, and a "
                        f"{prolonged_stall_seconds}s segment stall: "
                        f"injected={transient_hls['injected']}, "
                        f"stall={prolonged_stall_observed}, requests={transient_hls['segments']}"
                    )
                    page.locator("video").evaluate("video => video.pause()")
                    deadline = time.monotonic() + 10
                    saved = None
                    while time.monotonic() < deadline:
                        saved = index.get_playback_progress(principal_scope, work_id, edition_id)
                        if saved and saved["position_ms"] >= 1_000:
                            break
                        time.sleep(0.1)
                    video_state = page.locator("video").evaluate(
                        "video => ({width: video.videoWidth, height: video.videoHeight, time: video.currentTime})",
                    )
                    switch_position = video_state["time"]
                    prior_track_session_id = hls_body["session_id"]
                    unauthorized_close = page.request.delete(
                        origin + f"/api/v1/media/hls/{prior_track_session_id}",
                        headers={
                            "Authorization": f"Bearer {create_jwt(keypair, ['write'], subject='other-user')}",
                        },
                    )
                    if unauthorized_close.status != 403:
                        raise SystemExit(
                            "A different principal could close the viewer HLS session: "
                            f"HTTP {unauthorized_close.status}"
                        )
                    page.get_by_label("Audio track").select_option("1")
                    page.get_by_label("Subtitles (burned into video)").select_option("")
                    with page.expect_response(
                        lambda response: response.url.endswith("/hls")
                        and response.request.method == "POST",
                        timeout=45_000,
                    ) as switched_hls_response, page.expect_response(
                        lambda response: response.url.endswith(
                            f"/api/v1/media/hls/{prior_track_session_id}"
                        ) and response.request.method == "DELETE",
                        timeout=45_000,
                    ) as closed_hls_response:
                        page.get_by_role("button", name="Apply track changes").click()
                    switched_hls_body = switched_hls_response.value.json()
                    if closed_hls_response.value.status != 204:
                        raise SystemExit(
                            "The superseded viewer HLS session was not closed after track handoff: "
                            f"HTTP {closed_hls_response.value.status}"
                        )
                    if (
                        switched_hls_body.get("session_id") == hls_body["session_id"]
                        or switched_hls_body.get("audio_stream_index") != 1
                        or switched_hls_body.get("audio_language") != "eng"
                        or switched_hls_body.get("subtitle_stream_index") is not None
                    ):
                        raise SystemExit(
                            "The mid-playback track change did not create a distinct English, "
                            f"subtitle-free HLS session: {switched_hls_body}"
                        )
                    switched_session = index.get_hls_session(
                        switched_hls_body["session_id"], principal_scope,
                    )
                    if (
                        switched_session is None
                        or switched_session.audio_stream_index != 1
                        or switched_session.subtitle_stream_index is not None
                    ):
                        raise SystemExit("The replacement HLS session did not persist the new track choice.")
                    if index.get_hls_session(prior_track_session_id, principal_scope) is not None:
                        raise SystemExit("The old HLS session remained active after the track handoff.")
                    closed_master = page.request.get(
                        origin + hls_body["master_url"],
                        headers={"Authorization": f"Bearer {auth_tokens[-1]}"},
                    )
                    if closed_master.status != 404:
                        raise SystemExit(
                            "The closed HLS session still served its master playlist: "
                            f"HTTP {closed_master.status}"
                        )
                    page.wait_for_function(
                        f"""() => {{
                          const video = document.querySelector('video');
                          return video?.videoWidth === 640 && !video.paused
                            && video.currentTime >= {max(0, switch_position - 0.1)};
                        }}""",
                        timeout=30_000,
                    )
                    switched_playback = page.locator("video").evaluate(
                        "video => ({time: video.currentTime, paused: video.paused})",
                    )
                    if switched_playback["time"] < switch_position - 0.1:
                        raise SystemExit(
                            "Playback resumed before its previous presentation position: "
                            f"before={switch_position:.3f}, after={switched_playback['time']:.3f}"
                        )
                    page.locator("video").evaluate("video => video.pause()")
                    hls_body = switched_hls_body
                    print(
                        "Changed audio/subtitle tracks during HLS playback and resumed at "
                        f"{switched_playback['time']:.2f}s from the previous {switch_position:.2f}s position."
                    )
                    adaptive_api_start = len(api_responses)
                    network = page.context.new_cdp_session(page)
                    network.send("Network.enable")
                    network.send("Network.emulateNetworkConditions", {
                        "offline": False, "latency": 150,
                        "downloadThroughput": 32 * 1024,
                        "uploadThroughput": 16 * 1024,
                        "connectionType": "cellular2g",
                    })
                    page.locator("video").evaluate("video => void video.play()")
                    try:
                        deadline = time.monotonic() + 45
                        while time.monotonic() < deadline:
                            adaptive_segments = [
                                (path, status)
                                for path, status in api_responses[adaptive_api_start:]
                                if f"/api/v1/media/hls/{hls_body['session_id']}/" in path
                                and "/240p/segment_" in path
                            ]
                            if any(status == 200 for _path, status in adaptive_segments):
                                break
                            page.wait_for_timeout(200)
                    finally:
                        network.send("Network.emulateNetworkConditions", {
                            "offline": False, "latency": 0,
                            "downloadThroughput": -1, "uploadThroughput": -1,
                        })
                        network.detach()
                    adaptive_segments = [
                        (path, status)
                        for path, status in api_responses[adaptive_api_start:]
                        if f"/api/v1/media/hls/{hls_body['session_id']}/" in path
                        and "/240p/segment_" in path
                    ]
                    if not any(status == 200 for _path, status in adaptive_segments):
                        raise SystemExit(
                            "Bandwidth reduction did not switch the controller-backed HLS session "
                            f"to its 240p rendition; requests={adaptive_segments}"
                        )
                    page.locator("video").evaluate("video => video.pause()")
                    print(
                        "Chromium downshifted the active controller-backed HLS session to 240p "
                        f"under a 32 KiB/s emulated link: {adaptive_segments}"
                    )
                    if not auth_tokens or not auth_tokens[-1]:
                        raise SystemExit("The named-user login did not return a JWT.")

                    # Restart the controller against a newly opened SQLite index;
                    # its published package and viewer-bound session must survive.
                    old_session_id = hls_body["session_id"]
                    stop_controller(listener, server, server_thread)
                    restarted_index = MediaIndex(restored_index_path)
                    persisted_session = restarted_index.get_hls_session(old_session_id, principal_scope)
                    if persisted_session is None:
                        raise SystemExit("The durable HLS session was lost across index reopen.")
                    restarted_app = build_app(
                        AppState(), ScenarioManager(work / "scenarios.json", AppState()),
                        auth_config=AuthConfig(enabled=True), user_manager=users,
                        jwt_keypair=keypair,
                    )
                    restarted_app.state.media_catalog_runtime = (
                        restarted_index, LocalFixtureAdapter(), principal_scope, viewer.id,
                    )
                    restarted_app.state.media_index = restarted_index
                    restarted_app.state.movie_watch_runtime = (voice_config, viewer.id)
                    restarted_app.middleware("http")(observe_direct_delivery)
                    restarted_app.middleware("http")(delay_direct_content)
                    listener, server, server_thread, port = start_controller(restarted_app)
                    origin = f"http://127.0.0.1:{port}"
                    direct_url = origin + ticket["content_url"]
                    auth_header = {"Authorization": f"Bearer {auth_tokens[-1]}"}
                    master = page.request.get(origin + hls_body["master_url"], headers=auth_header)
                    if master.status != 200:
                        raise SystemExit(f"Persisted HLS manifest failed after restart: HTTP {master.status}")
                    variant_relative = next(
                        line for line in master.text().splitlines()
                        if line.strip() and not line.startswith("#")
                    )
                    variant_url = urljoin(origin + hls_body["master_url"], variant_relative)
                    variant = page.request.get(variant_url, headers=auth_header)
                    if variant.status != 200:
                        raise SystemExit(f"Persisted HLS variant failed after restart: HTTP {variant.status}")
                    segment_relative = next(
                        line for line in variant.text().splitlines()
                        if line.strip() and not line.startswith("#")
                    )
                    segment = page.request.get(urljoin(variant_url, segment_relative), headers=auth_header)
                    if segment.status != 200 or not segment.body():
                        raise SystemExit(f"Persisted HLS segment failed after restart: HTTP {segment.status}")

                    # The browser's JWT is memory-only; authenticate again and
                    # reopen the item to verify that the UI resumes its checkpoint.
                    saved_before_restart = restarted_index.get_playback_progress(
                        principal_scope, work_id, edition_id,
                    )
                    if not saved_before_restart:
                        raise SystemExit("Playback progress was not durable across controller restart.")
                    page_errors.clear()
                    page.goto(origin + "/ui/login", wait_until="domcontentloaded")
                    page.get_by_label("Username (optional)").fill("qualification")
                    page.get_by_label("Password").fill("qualification-password")
                    page.get_by_role("button", name="Sign in").click()
                    page.get_by_role("link", name="Media").click()
                    page.get_by_text("Unavailable Controller Fixture", exact=True).wait_for(timeout=10_000)
                    page.get_by_label("Search media").fill("Controller Browser Fixture")
                    page.get_by_role("button", name="Search catalog").click()
                    page.get_by_role("button", name="Play").wait_for(timeout=15_000)
                    page.get_by_role("button", name="Play").click()
                    page.get_by_label("Audio track").select_option("1")
                    page.get_by_label("Subtitles (burned into video)").select_option("")
                    page.evaluate("""() => {
                      window.__resumeSeek = [];
                      document.addEventListener('seeked', event => {
                        if (event.target instanceof HTMLVideoElement) {
                          window.__resumeSeek.push(event.target.currentTime);
                        }
                      }, true);
                    }""")
                    with page.expect_response(
                        lambda response: response.url.endswith("/hls")
                        and response.request.method == "POST",
                        timeout=90_000,
                    ) as resumed_hls_response:
                        page.get_by_role("button", name="Start playback").click()
                    if resumed_hls_response.value.status not in {200, 201}:
                        raise SystemExit(
                            "Controller could not create a resumed HLS session: "
                            f"HTTP {resumed_hls_response.value.status}"
                        )
                    resumed_session = resumed_hls_response.value.json()
                    if resumed_session.get("session_id") != old_session_id:
                        raise SystemExit("Controller did not reuse the matching durable HLS package.")
                    resume_seconds = saved_before_restart["position_ms"] / 1000
                    page.wait_for_function(
                        f"window.__resumeSeek?.some(position => Math.abs(position - {resume_seconds}) < 0.4)",
                        timeout=30_000,
                    )
                    page.wait_for_function(
                        f"document.querySelector('video')?.currentTime >= {resume_seconds}",
                        timeout=30_000,
                    )
                    required_paths = (
                        "/api/v1/media/watchlist",
                        "/api/v1/media/catalog/search", "/api/v1/media/offers/select",
                        "/api/v1/media/offers/offer%3Acontroller-browser-fixture/tracks",
                        "/api/v1/media/progress", "/api/v1/media/hls/",
                    )
                    if not saved or saved["position_ms"] < 1_000:
                        raise SystemExit("The real controller did not persist browser playback progress.")
                    if page_errors:
                        raise SystemExit("Browser errors: " + "; ".join(page_errors))
                    failed = [
                        (path, status)
                        for path, status in api_responses
                        if status >= 400 and not (
                            status == 404
                            and path.startswith("/api/v1/media/catalog/artwork/")
                        ) and not (
                            "segment_00000.ts" in transient_hls["injected"]
                            and path.endswith("/segment_00000.ts")
                            and status == 503
                        ) and not (
                            transient_hls["injected"].get("master.m3u8") == "http-503"
                            and path == f"/api/v1/media/hls/{transient_hls['session_id']}/master.m3u8"
                            and status == 503
                        )
                    ]
                    if failed:
                        raise SystemExit(f"Controller media API requests failed: {failed}")
                    if not all(any(path.startswith(required) for path, _ in api_responses)
                               for required in required_paths):
                        raise SystemExit(f"Browser did not exercise all required API paths: {api_responses}")
                    revocation_anchor = min(resume_seconds, 2.0)
                    page.locator("video").evaluate(
                        f"""video => {{
                          video.pause();
                          video.currentTime = {revocation_anchor};
                          void video.play();
                        }}""",
                    )
                    try:
                        page.wait_for_function(
                        f"""() => {{
                          const video = document.querySelector('video');
                          if (!video || video.currentTime < {revocation_anchor + 0.5}) return false;
                          for (let i = 0; i < video.buffered.length; i++) {{
                            if (video.buffered.start(i) <= video.currentTime + 0.05
                              && video.buffered.end(i) >= video.currentTime + 2) return true;
                          }}
                          return false;
                        }}""",
                        timeout=15_000,
                        )
                    except Exception as exc:
                        buffer_state = page.locator("video").evaluate("""video => ({
                          currentTime: video.currentTime,
                          duration: video.duration,
                          readyState: video.readyState,
                          paused: video.paused,
                          buffered: Array.from({length: video.buffered.length}, (_, i) => [
                            video.buffered.start(i), video.buffered.end(i),
                          ]),
                        })""")
                        raise SystemExit(
                            f"Could not establish active HLS buffer for revocation: {buffer_state}: {exc}"
                        ) from exc
                    page.locator("video").evaluate("""video => {
                      const bufferedRanges = Array.from(
                        {length: video.buffered.length}, (_, i) => [
                          video.buffered.start(i), video.buffered.end(i),
                        ],
                      );
                      const current = video.currentTime;
                      const currentRange = bufferedRanges.find(
                        ([start, end]) => start <= current + 0.05 && end >= current,
                      );
                      window.__postGrantRevoke = {
                        startPosition: current,
                        bufferedEnd: currentRange ? currentRange[1] : current,
                        bufferedRanges,
                        lastPresentedPosition: video.currentTime,
                        startedAt: performance.now(),
                        terminalAt: null,
                        terminalReason: null,
                      };
                      const state = window.__postGrantRevoke;
                      for (const event of ['timeupdate', 'playing', 'seeked']) {
                        video.addEventListener(event, () => {
                          state.lastPresentedPosition = Math.max(
                            state.lastPresentedPosition, video.currentTime,
                          );
                        });
                      }
                      const markTerminal = reason => {
                        if (state.terminalAt !== null) return;
                        state.terminalAt = {
                          position: Math.max(state.lastPresentedPosition, video.currentTime),
                          time: performance.now(),
                        };
                        state.terminalReason = reason;
                      };
                      for (const event of ['waiting', 'ended', 'pause', 'emptied']) {
                        video.addEventListener(event, () => markTerminal(event), { once: true });
                      }
                      return window.__postGrantRevoke;
                    }""")
                    with page.expect_response(
                        lambda response: "/api/v1/media/hls/" in response.url
                        and response.status in {401, 403, 404},
                        timeout=20_000,
                    ) as denied_hls_response:
                        if not restarted_index.revoke_offer_grant(
                            principal_scope, "grant:controller-browser-fixture",
                        ):
                            raise SystemExit("Could not revoke the viewer grant during active HLS playback.")
                    page.wait_for_function(
                        "window.__postGrantRevoke?.terminalAt !== null", timeout=10_000,
                    )
                    post_revoke = page.locator("video").evaluate("video => window.__postGrantRevoke")
                    continuation_seconds = (
                        post_revoke["terminalAt"]["position"] - post_revoke["startPosition"]
                    )
                    buffered_seconds = post_revoke["bufferedEnd"] - post_revoke["startPosition"]
                    if continuation_seconds < 0 or continuation_seconds > 10.5 or buffered_seconds > 10.5:
                        raise SystemExit(
                            "Post-revocation HLS playback exceeded the 10-second local buffer bound: "
                            f"{post_revoke}"
                        )
                    revocation_failures = [
                        (path, status) for path, status in api_responses
                        if path.startswith("/api/v1/media/hls/") and status in {401, 403, 404}
                    ]
                    if not revocation_failures:
                        raise SystemExit(
                            "The browser did not observe a denied HLS request after grant revocation."
                        )
                    if denied_hls_response.value.status not in {401, 403, 404}:
                        raise SystemExit("The HLS request after grant revocation was not denied.")
                    page.get_by_role("status").filter(
                        has_text="HLS playback stopped:",
                    ).wait_for(timeout=20_000)
                    cleanup_deadline = time.monotonic() + 5
                    while (
                        restarted_index.get_hls_session(resumed_session["session_id"], principal_scope)
                        is not None and time.monotonic() < cleanup_deadline
                    ):
                        time.sleep(0.05)
                    if restarted_index.get_hls_session(
                        resumed_session["session_id"], principal_scope,
                    ) is not None:
                        raise SystemExit(
                            "Fatal HLS failure left the revoked durable playback session active."
                        )
                    print("Fatal HLS failure closed the revoked durable playback session.")
                    revoked_direct_response = page.request.get(
                        direct_url,
                        headers={"Range": f"bytes={offset}-{range_end}"},
                    )
                    if revoked_direct_response.status != 404 or len(revoked_direct_response.body()) > 1024:
                        raise SystemExit(
                            "The path-scoped direct-play ticket delivered media after grant revocation: "
                            f"HTTP {revoked_direct_response.status}, "
                            f"body_bytes={len(revoked_direct_response.body())}"
                        )
                    # Exercise native direct play with the provider adapter absent;
                    # path resolution must use the registered root-relative record.
                    restarted_app.state.media_catalog_runtime = (
                        restarted_index, None, principal_scope, viewer.id,
                    )
                    page.get_by_label("Search media").fill("Controller Direct Fixture")
                    page.get_by_role("button", name="Search catalog").click()
                    page.get_by_role("button", name="Play").wait_for(timeout=15_000)
                    with page.expect_response(
                        lambda response: response.url.endswith(
                            "/api/v1/media/offers/offer%3Acontroller-direct-fixture/tracks"
                        ),
                        timeout=15_000,
                    ) as direct_ui_tracks_response:
                        page.get_by_role("button", name="Play").click()
                    if direct_ui_tracks_response.value.status != 200:
                        raise SystemExit(
                            "Native direct-play track discovery failed without the provider adapter: "
                            f"HTTP {direct_ui_tracks_response.value.status} "
                            f"{direct_ui_tracks_response.value.text()[:300]}"
                        )
                    direct_ui_track_payload = direct_ui_tracks_response.value.json()
                    page.get_by_role("button", name="Start playback").wait_for(timeout=15_000)
                    direct_ui_request_start = len(direct_delivery_requests)
                    page.get_by_role("button", name="Start playback").click()
                    page.wait_for_function(
                        "document.querySelector('video')?.currentTime >= 0.5", timeout=15_000,
                    )
                    direct_ui_seek = page.locator("video").evaluate("""async video => {
                      const seeked = new Promise(resolve =>
                        video.addEventListener('seeked', () => resolve(true), { once: true }));
                      video.currentTime = 20;
                      const completed = await Promise.race([
                        seeked,
                        new Promise(resolve => setTimeout(() => resolve(false), 10000)),
                      ]);
                      video.pause();
                      return {
                        completed,
                        currentTime: video.currentTime,
                        duration: video.duration,
                        seeking: video.seeking,
                        readyState: video.readyState,
                        buffered: Array.from({length: video.buffered.length}, (_, i) => [
                          video.buffered.start(i), video.buffered.end(i),
                        ]),
                        src: video.currentSrc,
                      };
                    }""")
                    direct_ui_progress = None
                    progress_deadline = time.monotonic() + 5
                    while time.monotonic() < progress_deadline:
                        direct_ui_progress = restarted_index.get_playback_progress(
                            principal_scope, direct_work_id, direct_edition_id,
                        )
                        if direct_ui_progress and direct_ui_progress["position_ms"] >= 19_000:
                            break
                        time.sleep(0.05)
                    direct_ui_requests = direct_delivery_requests[direct_ui_request_start:]
                    direct_ui_offset_ranges = [
                        (range_header, status) for range_header, status in direct_ui_requests
                        if range_header and range_header != "bytes=0-" and status == 206
                    ]
                    direct_ui_codec_support = page.locator("video").evaluate("""video => ({
                      mp4: video.canPlayType('video/mp4'),
                      av1: video.canPlayType('video/mp4; codecs="av01.0.08M.08,mp4a.40.2"'),
                    })""")
                    direct_ui_dimensions = page.locator("video").evaluate(
                        "video => ({width: video.videoWidth, height: video.videoHeight})",
                    )
                    if (
                        not direct_ui_seek["src"].endswith("/content")
                        or not direct_ui_seek["completed"]
                        or not 19.9 <= direct_ui_seek["currentTime"] <= 20.5
                        or direct_ui_dimensions != {"width": direct_width, "height": direct_height}
                        or not direct_ui_offset_ranges
                        or not direct_ui_progress
                        or direct_ui_progress["position_ms"] < 19_000
                    ):
                        raise SystemExit(
                            "The shipped media UI direct-play path did not seek and persist progress: "
                            f"seek={direct_ui_seek}, ranges={direct_ui_requests}, "
                            f"dimensions={direct_ui_dimensions}, "
                            f"progress={direct_ui_progress}, tracks={direct_ui_track_payload}, "
                            f"codec_support={direct_ui_codec_support}"
                        )
                    # Reopen the same durable index behind a fresh controller,
                    # then confirm the native offer resumes from its saved progress.
                    stop_controller(listener, server, server_thread)
                    resume_index = MediaIndex(restored_index_path)
                    resume_app = build_app(
                        AppState(), ScenarioManager(work / "scenarios.json", AppState()),
                        auth_config=AuthConfig(enabled=True), user_manager=users,
                        jwt_keypair=keypair,
                    )
                    resume_app.state.media_catalog_runtime = (
                        resume_index, None, principal_scope, viewer.id,
                    )
                    resume_app.state.media_index = resume_index
                    resume_listener, resume_server, resume_thread, resume_port = start_controller(resume_app)
                    listener, server, server_thread = resume_listener, resume_server, resume_thread
                    origin = f"http://127.0.0.1:{resume_port}"
                    page.goto(origin + "/ui/login", wait_until="domcontentloaded")
                    page.get_by_label("Username (optional)").fill("qualification")
                    page.get_by_label("Password").fill("qualification-password")
                    page.get_by_role("button", name="Sign in").click()
                    page.get_by_role("link", name="Media").click()
                    page.get_by_label("Search media").wait_for(timeout=10_000)
                    page.get_by_label("Search media").fill("Controller Direct Fixture")
                    page.get_by_role("button", name="Search catalog").click()
                    # The saved title can also appear in Continue Watching after restart.
                    resumed_results = page.get_by_role("list", name="Catalog results", exact=True)
                    resumed_results.get_by_text("Controller Direct Fixture", exact=True).wait_for(timeout=10_000)
                    with page.expect_response(
                        lambda response: response.url.endswith(
                            "/api/v1/media/offers/offer%3Acontroller-direct-fixture/tracks"
                        ),
                        timeout=15_000,
                    ) as resumed_native_tracks:
                        resumed_results.get_by_role("button", name="Play", exact=True).click()
                    if resumed_native_tracks.value.status != 200:
                        raise SystemExit("Native track probing failed after controller restart.")
                    saved_progress = resume_index.get_playback_progress(
                        principal_scope, direct_work_id, direct_edition_id,
                    )
                    if not saved_progress:
                        raise SystemExit("Native direct progress missing after controller restart.")
                    saved_seconds = int(saved_progress["position_ms"]) // 1000
                    page.get_by_text(
                        f"Start playback resumes at {saved_seconds // 60}:{saved_seconds % 60:02d}.", exact=True,
                    ).wait_for(timeout=10_000)
                    page.get_by_role("button", name="Start playback").click()
                    page.wait_for_function(
                        "document.querySelector('video')?.currentTime >= 19", timeout=15_000,
                    )
                    resumed_native_time = page.locator("video").evaluate("video => video.currentTime")
                    if not 19 <= resumed_native_time <= 21:
                        raise SystemExit(
                            f"Native playback did not resume near 20 seconds: {resumed_native_time:.2f}s"
                        )
                    page.get_by_label("Search media").fill("Native Subtitle Fixture")
                    page.get_by_role("button", name="Search catalog").click()
                    page.get_by_text("Native Subtitle Fixture", exact=True).wait_for(timeout=10_000)
                    page.get_by_role("button", name="Edit metadata").click()
                    page.get_by_text(
                        "Provider facts loaded for Native Subtitle Fixture. Local corrections are stored separately.",
                        exact=True,
                    ).wait_for(timeout=10_000)
                    page.get_by_label("Reviewed external ID").fill("987654")
                    page.get_by_role("button", name="Check linked items").click()
                    page.get_by_text(
                        f"Found {2 if identity_collision_number is not None else 1} fresh "
                        "catalog item(s) with this exact work identity.", exact=True,
                    ).wait_for(timeout=10_000)
                    _wait_for_enabled_button(page, "Save reviewed identity")
                    page.get_by_role("button", name="Save reviewed identity").click()
                    page.get_by_text(
                        "Reviewed tmdb:987654; the file keeps its own edition identity and provider facts remain unchanged.",
                    ).wait_for(timeout=10_000)
                    _wait_for_enabled_button(page, "Check linked items")
                    page.get_by_role("button", name="Check linked items").click()
                    page.get_by_text(
                        f"Found {3 if identity_collision_number is not None else 2} fresh "
                        "catalog item(s) with this exact work identity.", exact=True,
                    ).wait_for(timeout=10_000)
                    _wait_for_enabled_button(page, "Review item")
                    reviewed_candidate_title = identity_collision_title or "Controller Browser Fixture"
                    page.get_by_role("listitem").filter(
                        has_text=reviewed_candidate_title,
                    ).get_by_role("button", name="Review item").click()
                    page.get_by_role("heading", name=f"Metadata: {reviewed_candidate_title}").wait_for(
                        timeout=10_000,
                    )
                    page.locator('section[aria-labelledby="metadata-editor-heading"]').get_by_role(
                        "button", name="Close",
                    ).click()
                    _wait_for_enabled_button(page, "Edit metadata")
                    page.get_by_role("button", name="Edit metadata").click()
                    page.get_by_text(
                        "Provider facts loaded for Native Subtitle Fixture. Local corrections are stored separately.",
                        exact=True,
                    ).wait_for(timeout=10_000)
                    _wait_for_enabled_button(page, "Check linked items")
                    page.get_by_label("Reviewed external ID").fill("987654321")
                    page.get_by_role("button", name="Check linked items").click()
                    page.get_by_text(
                        "Found 0 fresh catalog item(s) with this exact work identity.", exact=True,
                    ).wait_for(timeout=10_000)
                    _wait_for_enabled_button(page, "Save reviewed identity")
                    page.get_by_role("button", name="Save reviewed identity").click()
                    page.get_by_text(
                        "Reviewed tmdb:987654321; the file keeps its own edition identity and provider facts remain unchanged.",
                    ).wait_for(timeout=10_000)
                    linked_native_item = resume_index.get_catalog_item(
                        principal_scope, "ozma-local", native_subtitle_item_id,
                    )
                    linked_native_offer = resume_index.get_delivery_offer(
                        principal_scope, native_subtitle_offer.offer_id,
                    )
                    collision_candidates, collision_truncated = (
                        resume_index.get_fresh_catalog_items_for_identity(
                            principal_scope, "movie", "tmdb", "987654",
                        )
                    )
                    corrected_candidates, corrected_truncated = (
                        resume_index.get_fresh_catalog_items_for_identity(
                            principal_scope, "movie", "tmdb", "987654321",
                        )
                    )
                    if (
                        linked_native_item is None
                        or linked_native_item["media_identity"]["work_id"] != "movie:tmdb:987654321"
                        or linked_native_item["provider_ids"]
                        or linked_native_offer is None
                        or linked_native_offer.work_id != linked_native_item["media_identity"]["work_id"]
                        or collision_truncated or corrected_truncated
                        or [(row["provider"], row["provider_item_id"]) for row in collision_candidates]
                        != (
                            [("jellyfin", f"fixture:browse-{identity_collision_number:03d}"),
                             ("jellyfin", provider_item_id)]
                            if identity_collision_number is not None
                            else [("jellyfin", provider_item_id)]
                        )
                        or [(row["provider"], row["provider_item_id"]) for row in corrected_candidates]
                        != [("ozma-local", native_subtitle_item_id)]
                    ):
                        raise SystemExit(
                            "The UI identity review did not resolve the mistaken work collision coherently."
                        )
                    native_subtitle_work_id = linked_native_item["media_identity"]["work_id"]
                    page.get_by_label("Search media").fill("Controller Direct Fixture")
                    page.get_by_role("button", name="Search catalog").click()
                    page.get_by_text("Controller Direct Fixture", exact=True).wait_for(timeout=10_000)
                    page.get_by_role("button", name="Edit metadata").click()
                    page.get_by_text(
                        "Provider facts loaded for Controller Direct Fixture. Local corrections are stored separately.",
                        exact=True,
                    ).wait_for(timeout=10_000)
                    page.get_by_label("Reviewed external ID").fill("987656")
                    page.get_by_role("button", name="Check linked items").click()
                    page.get_by_text(
                        "Found 1 fresh catalog item(s) with this exact work identity.", exact=True,
                    ).wait_for(timeout=10_000)
                    _wait_for_enabled_button(page, "Save reviewed identity")
                    page.get_by_role("button", name="Save reviewed identity").click()
                    page.get_by_text(
                        "Reviewed tmdb:987656; the file keeps its own edition identity and provider facts remain unchanged.",
                    ).wait_for(timeout=10_000)
                    reviewed_direct_item = resume_index.get_catalog_item(
                        principal_scope, "ozma-local", direct_provider_item_id,
                    )
                    reviewed_direct_offer = resume_index.get_delivery_offer(
                        principal_scope, direct_offer.offer_id,
                    )
                    direct_identity_candidates, direct_identity_truncated = (
                        resume_index.get_fresh_catalog_items_for_identity(
                            principal_scope, "movie", "tmdb", "987656",
                        )
                    )
                    if (
                        reviewed_direct_item is None
                        or reviewed_direct_item["media_identity"]["work_id"] != "movie:tmdb:987656"
                        or reviewed_direct_item["provider_ids"]
                        or reviewed_direct_offer is None
                        or reviewed_direct_offer.work_id != reviewed_direct_item["media_identity"]["work_id"]
                        or direct_identity_truncated
                        or [(row["provider"], row["provider_item_id"])
                            for row in direct_identity_candidates]
                        != [("jellyfin", direct_provider_item_id), ("ozma-local", direct_provider_item_id)]
                    ):
                        raise SystemExit(
                            "Reviewing a second native item changed provider facts or left its offer miskeyed."
                        )
                    page.get_by_label("Search media").fill("Native Subtitle Fixture")
                    page.get_by_role("button", name="Search catalog").click()
                    page.get_by_text("Native Subtitle Fixture", exact=True).wait_for(timeout=10_000)
                    with page.expect_response(
                        lambda response: response.url.endswith(
                            "/api/v1/media/offers/offer%3Acontroller-native-subtitle-fixture/tracks"
                        ),
                        timeout=15_000,
                    ) as native_subtitle_tracks_response:
                        page.get_by_role("button", name="Play").click()
                    native_subtitle_tracks = native_subtitle_tracks_response.value.json()
                    if (
                        native_subtitle_tracks_response.value.status != 200
                        or not any(
                            track.get("stream_index") == 2 and track.get("codec") == "mov_text"
                            for track in native_subtitle_tracks.get("subtitle_tracks", [])
                        )
                    ):
                        raise SystemExit(
                            "The native catalog offer did not expose its embedded subtitle: "
                            f"HTTP {native_subtitle_tracks_response.value.status}, {native_subtitle_tracks}"
                        )
                    page.get_by_label("Subtitles (burned into video)").select_option("")
                    with page.expect_response(
                        lambda response: response.url.endswith("/hls")
                        and response.request.method == "POST",
                        timeout=60_000,
                    ) as native_baseline_response:
                        page.get_by_role("button", name="Start playback").click()
                    if native_baseline_response.value.status not in {200, 201}:
                        raise SystemExit("The native subtitle-free HLS baseline did not start.")
                    page.wait_for_function(
                        "document.querySelector('video')?.videoWidth === 640", timeout=45_000,
                    )
                    page.locator("video").evaluate("""async video => {
                      video.currentTime = 3;
                      await new Promise(resolve => video.addEventListener('seeked', resolve, {once:true}));
                      video.pause();
                    }""")
                    baseline_caption_region = page.locator("video").evaluate("""video => {
                      const canvas = document.createElement('canvas');
                      canvas.width = video.videoWidth; canvas.height = video.videoHeight;
                      const context = canvas.getContext('2d'); context.drawImage(video, 0, 0);
                      const frame = context.getImageData(0, 0, canvas.width, canvas.height).data;
                      const pixels = [];
                      for (let y = 285; y < 355; y++) for (let x = 120; x < 520; x++) {
                        const offset = (y * canvas.width + x) * 4;
                        pixels.push(frame[offset], frame[offset + 1], frame[offset + 2]);
                      }
                      return pixels;
                    }""")
                    page.get_by_label("Subtitles (burned into video)").select_option("2")
                    with page.expect_response(
                        lambda response: response.url.endswith("/hls")
                        and response.request.method == "POST",
                        timeout=60_000,
                    ) as native_caption_response:
                        page.get_by_role("button", name="Apply track changes").click()
                    native_caption_session = native_caption_response.value.json()
                    if (
                        native_caption_response.value.status not in {200, 201}
                        or native_caption_session.get("subtitle_stream_index") != 2
                        or native_caption_session.get("subtitle_language") != "eng"
                    ):
                        raise SystemExit(
                            "The native offer subtitle was not selected in the HLS session: "
                            f"{native_caption_session}"
                        )
                    page.wait_for_function(
                        "document.querySelector('video')?.videoWidth === 640", timeout=45_000,
                    )
                    page.locator("video").evaluate("""async video => {
                      video.currentTime = 3;
                      await new Promise(resolve => video.addEventListener('seeked', resolve, {once:true}));
                      await video.play();
                      await new Promise(resolve => video.requestVideoFrameCallback(resolve));
                      video.pause();
                    }""")
                    caption_region = page.locator("video").evaluate("""video => {
                      const canvas = document.createElement('canvas');
                      canvas.width = video.videoWidth; canvas.height = video.videoHeight;
                      const context = canvas.getContext('2d'); context.drawImage(video, 0, 0);
                      const frame = context.getImageData(0, 0, canvas.width, canvas.height).data;
                      const pixels = [];
                      for (let y = 285; y < 355; y++) for (let x = 120; x < 520; x++) {
                        const offset = (y * canvas.width + x) * 4;
                        pixels.push(frame[offset], frame[offset + 1], frame[offset + 2]);
                      }
                      return pixels;
                    }""")
                    native_subtitle_progress = None
                    native_progress_deadline = time.monotonic() + 5
                    while time.monotonic() < native_progress_deadline:
                        native_subtitle_progress = resume_index.get_playback_progress(
                            principal_scope, native_subtitle_work_id, native_subtitle_edition_id,
                        )
                        if native_subtitle_progress and native_subtitle_progress["position_ms"] >= 2_500:
                            break
                        time.sleep(0.05)
                    changed_caption_pixels = sum(
                        1 for offset in range(0, len(caption_region), 3)
                        if sum(
                            (baseline_caption_region[offset + channel]
                             - caption_region[offset + channel]) ** 2
                            for channel in range(3)
                        ) >= 90 ** 2
                    )
                    if changed_caption_pixels < 500:
                        raise SystemExit(
                            "Chromium showed no material caption-region change for the native "
                            f"mov_text HLS offer: {changed_caption_pixels} pixels"
                        )
                    if (
                        not native_subtitle_progress
                        or native_subtitle_progress["position_ms"] < 2_500
                    ):
                        raise SystemExit(
                            "Native subtitle HLS playback did not persist its viewer progress: "
                            f"{native_subtitle_progress}"
                        )
                    print(
                        "Chromium rendered the embedded native mov_text subtitle: HLS selected "
                        f"stream 2, persisted {native_subtitle_progress['position_ms']} ms, and "
                        f"changed {changed_caption_pixels} pixels in the caption region versus "
                        "subtitle-free HLS from the same native offer."
                    )
                    native_hls_session_id = native_caption_session["session_id"]
                    native_auth_header = {"Authorization": f"Bearer {auth_tokens[-1]}"}
                    native_master = page.request.get(
                        origin + native_caption_session["master_url"],
                        headers=native_auth_header,
                    )
                    if native_master.status != 200:
                        raise SystemExit(
                            "The authorized native HLS master was unavailable before revocation: "
                            f"HTTP {native_master.status}"
                        )
                    native_variant_relative = next(
                        line for line in native_master.text().splitlines()
                        if line.strip() and not line.startswith("#")
                    )
                    native_variant_url = urljoin(
                        origin + native_caption_session["master_url"], native_variant_relative,
                    )
                    native_variant = page.request.get(
                        native_variant_url, headers=native_auth_header,
                    )
                    if native_variant.status != 200:
                        raise SystemExit(
                            "The authorized native HLS variant was unavailable before revocation: "
                            f"HTTP {native_variant.status}"
                        )
                    native_segment_relative = next(
                        line for line in native_variant.text().splitlines()
                        if line.strip() and not line.startswith("#")
                    )
                    native_segment_url = urljoin(native_variant_url, native_segment_relative)
                    native_segment = page.request.get(
                        native_segment_url, headers=native_auth_header,
                    )
                    if native_segment.status != 200 or not native_segment.body():
                        raise SystemExit(
                            "The authorized native HLS segment was unavailable before revocation: "
                            f"HTTP {native_segment.status}"
                        )
                    if not resume_index.revoke_offer_grant(
                        principal_scope, "grant:controller-native-subtitle-fixture",
                    ):
                        raise SystemExit("Could not revoke the native subtitle offer grant.")
                    native_revoked_segment = page.request.get(
                        native_segment_url, headers=native_auth_header,
                    )
                    if native_revoked_segment.status != 404:
                        raise SystemExit(
                            "A native HLS segment remained available after offer-grant revocation: "
                            f"HTTP {native_revoked_segment.status}"
                        )
                    print(
                        "Revoking the native subtitle offer grant denied a subsequent authenticated "
                        f"HLS segment read with HTTP {native_revoked_segment.status}; session "
                        f"{native_hls_session_id} remained bound to that grant."
                    )
                    resume_index.put_offer_grant(OfferGrant(
                        grant_id="grant:controller-native-subtitle-fatal",
                        offer_id=native_subtitle_offer.offer_id,
                        principal_scope=principal_scope,
                        permissions=frozenset({"playback.read"}),
                    ))
                    fatal_hls = {
                        "session_id": None, "master_path": None,
                        "injected": False, "armed": False,
                    }

                    def corrupt_hls_manifest(route) -> None:
                        request_path = urlsplit(route.request.url).path
                        match = re.search(
                            r"/api/v1/media/hls/([^/]+)/master\.m3u8$", request_path,
                        )
                        if (
                            fatal_hls["armed"]
                            and match
                            and match.group(1) != native_hls_session_id
                        ):
                            fatal_hls["session_id"] = match.group(1)
                            fatal_hls["master_path"] = request_path
                            fatal_hls["armed"] = False
                            fatal_hls["injected"] = True
                            route.fulfill(
                                status=200,
                                content_type="application/vnd.apple.mpegurl",
                                body="this is not an HLS playlist",
                            )
                            return
                        route.continue_()

                    page.route("**/api/v1/media/hls/**", corrupt_hls_manifest)
                    fatal_hls["armed"] = True
                    page.get_by_label("Subtitles (burned into video)").select_option("")
                    with page.expect_response(
                        lambda response: response.url.endswith("/hls")
                        and response.request.method == "POST",
                        timeout=45_000,
                    ) as fatal_hls_response:
                        page.get_by_role("button", name="Apply track changes").click()
                    fatal_hls_body = fatal_hls_response.value.json()
                    if fatal_hls_body["session_id"] != fatal_hls["session_id"]:
                        raise SystemExit(
                            "Malformed-manifest interception did not target the replacement session: "
                            f"intercepted={fatal_hls['session_id']}, "
                            f"created={fatal_hls_body['session_id']}"
                        )
                    try:
                        page.get_by_role("status").filter(
                            has_text="HLS playback stopped:",
                        ).wait_for(timeout=15_000)
                    except Exception as exc:
                        raise SystemExit(
                            "Fatal HLS manifest handling timed out: "
                            f"context={fatal_hls}, master={fatal_hls_body.get('master_url')!r}, "
                            f"status={page.get_by_role('status').all_inner_texts()}, "
                            f"responses={[row for row in api_responses if fatal_hls['session_id'] in row[0]]}, "
                            f"replacement={resume_index.get_hls_session(fatal_hls_body['session_id'], principal_scope)}, "
                            f"prior={resume_index.get_hls_session(native_hls_session_id, principal_scope)}: {exc}"
                        ) from exc
                    page.unroute("**/api/v1/media/hls/**", corrupt_hls_manifest)
                    cleanup_deadline = time.monotonic() + 5
                    while time.monotonic() < cleanup_deadline and any(
                        resume_index.get_hls_session(session_id, principal_scope) is not None
                        for session_id in (fatal_hls_body["session_id"], native_hls_session_id)
                    ):
                        time.sleep(0.05)
                    fatal_message = page.get_by_role("status").inner_text()
                    if (
                        fatal_hls_response.value.status not in {200, 201}
                        or not fatal_hls["injected"]
                        or "manifestParsingError" not in fatal_message
                        or "could not be closed" in fatal_message.lower()
                        or any(
                            resume_index.get_hls_session(session_id, principal_scope) is not None
                            for session_id in (fatal_hls_body["session_id"], native_hls_session_id)
                        )
                    ):
                        raise SystemExit(
                            "Fatal HLS manifest parsing did not clean up the replacement and prior "
                            f"sessions: injected={fatal_hls['injected']}, message={fatal_message!r}, "
                            f"replacement={resume_index.get_hls_session(fatal_hls_body['session_id'], principal_scope)}, "
                            f"prior={resume_index.get_hls_session(native_hls_session_id, principal_scope)}"
                        )
                    print(
                        "A malformed HLS master stopped playback and closed both the replacement "
                        "and prior durable sessions."
                    )
                    fatal_decode = {"session_id": None, "segments": [], "armed": True}

                    def corrupt_hls_segments(route) -> None:
                        request_path = urlsplit(route.request.url).path
                        match = re.search(r"/api/v1/media/hls/([^/]+)/", request_path)
                        if fatal_decode["armed"] and match and "/segment_" in request_path:
                            if fatal_decode["session_id"] is None:
                                fatal_decode["session_id"] = match.group(1)
                            if match.group(1) == fatal_decode["session_id"]:
                                fatal_decode["segments"].append(request_path)
                                route.fulfill(
                                    status=200,
                                    content_type="video/mp2t",
                                    body=(b"This is not an MPEG transport stream.\x00" * 2048),
                                )
                                return
                        route.continue_()

                    page.route("**/api/v1/media/hls/**", corrupt_hls_segments)
                    with page.expect_response(
                        lambda response: response.url.endswith("/hls")
                        and response.request.method == "POST",
                        timeout=45_000,
                    ) as fatal_decode_response:
                        page.get_by_role("button", name="Start playback").click()
                    fatal_decode_body = fatal_decode_response.value.json()
                    intercepted_decode_session = fatal_decode["session_id"]
                    fatal_decode["session_id"] = fatal_decode_body["session_id"]
                    if (
                        intercepted_decode_session is not None
                        and fatal_decode_body["session_id"] != intercepted_decode_session
                    ):
                        raise SystemExit(
                            "Invalid-segment interception did not target the created session: "
                            f"intercepted={intercepted_decode_session}, "
                            f"created={fatal_decode_body['session_id']}"
                        )
                    try:
                        page.get_by_role("status").filter(
                            has_text="HLS playback stopped:",
                        ).wait_for(timeout=45_000)
                    except Exception as exc:
                        raise SystemExit(
                            "Corrupted HLS segments did not reach fatal demux/decoder handling: "
                            f"session={fatal_decode}, status={page.get_by_role('status').all_inner_texts()}, "
                            f"responses={[row for row in api_responses if fatal_decode['session_id'] in row[0]]}: "
                            f"{exc}"
                        ) from exc
                    fatal_decode["armed"] = False
                    page.unroute("**/api/v1/media/hls/**", corrupt_hls_segments)
                    decode_cleanup_deadline = time.monotonic() + 5
                    while (
                        time.monotonic() < decode_cleanup_deadline
                        and resume_index.get_hls_session(
                            fatal_decode_body["session_id"], principal_scope,
                        ) is not None
                    ):
                        time.sleep(0.05)
                    decode_message = page.get_by_role("status").inner_text()
                    decode_session = resume_index.get_hls_session(
                        fatal_decode_body["session_id"], principal_scope,
                    )
                    corrupted_segment_responses = [
                        (path, status) for path, status in api_responses
                        if fatal_decode_body["session_id"] in path and "/segment_" in path
                    ]
                    if (
                        fatal_decode_response.value.status not in {200, 201}
                        or not fatal_decode["segments"]
                        or not any(status == 200 for _path, status in corrupted_segment_responses)
                        or "HLS playback stopped:" not in decode_message
                        or not any(
                            detail in decode_message.lower()
                            for detail in ("parsingerror", "bufferappend", "mediaerror")
                        )
                        or "could not be closed" in decode_message.lower()
                        or decode_session is not None
                    ):
                        raise SystemExit(
                            "Fatal HLS demux/decoder handling did not close the corrupted session: "
                            f"injected={fatal_decode}, responses={corrupted_segment_responses}, "
                            f"message={decode_message!r}, session={decode_session}"
                        )
                    print(
                        "Invalid HLS transport-stream segments reached fatal demux/decoder handling "
                        "and the durable session was closed: "
                        f"message={decode_message!r}, requests={len(fatal_decode['segments'])}"
                    )
                    print(f"Chromium: {browser.version}")
                    print(
                        "Real controller login, Seerr search, viewer-scoped watchlist, catalog search, "
                        "offer selection, track probe, and HLS playback passed.",
                    )
                    print("Authenticated direct-content byte range returned HTTP 206 with 1,024 bytes.")
                    print("Path-scoped direct-play ticket stopped serving after grant revocation.")
                    print(
                        "Shipped Media UI direct-play branch selected the MP4, sought to "
                        f"{direct_ui_dimensions['width']}x{direct_ui_dimensions['height']}, "
                        f"sought to {direct_ui_seek['currentTime']:.2f}s via {direct_ui_offset_ranges}, "
                        f"and persisted {direct_ui_progress['position_ms']} ms."
                    )
                    print(
                        "Native playback survived controller restart and resumed at "
                        f"{resumed_native_time:.2f}s without a provider adapter."
                    )
                    if not seerr_calls or len(seerr_calls) != 1:
                        raise SystemExit(f"Unexpected local Seerr fixture requests: {seerr_calls}")
                    print("Unavailable Seerr result saved to the watchlist without starting playback.")
                    print(
                        f"Decoded browser video: {video_state['width']}x{video_state['height']} "
                        f"at {video_state['time']:.2f}s",
                    )
                    print(f"Playback progress persisted at {saved['position_ms']} ms for the scoped viewer.")
                    print("Controller restart preserved the HLS manifest and segment for the authorized viewer.")
                    print("The resumed UI reused the matching durable HLS session.")
                    print(
                        f"Reauthenticated browser resumed at {resume_seconds:.2f}s after controller restart.",
                    )
                    print(
                        f"After grant revocation, HLS buffered {buffered_seconds:.2f}s and continued "
                        f"{continuation_seconds:.2f}s until {post_revoke['terminalReason']}; denied API requests: "
                        f"{revocation_failures}"
                    )
                    successful = sum(status < 400 for _path, status in api_responses)
                    print(f"Successful media API responses: {successful}/{len(api_responses)}")
                finally:
                    browser.close()
        finally:
            if server_thread.is_alive():
                stop_controller(listener, server, server_thread)
            seerr_server.shutdown()
            seerr_server.server_close()
            seerr_thread.join(timeout=2)
    for name, value in previous_env.items():
        if value is None:
            os.environ.pop(name, None)
        else:
            os.environ[name] = value


if __name__ == "__main__":
    main()
