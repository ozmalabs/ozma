#!/usr/bin/env python3
"""Qualify selected HDMV PGS image-subtitle burn-in with the local FFmpeg path.

The short source sample is fetched from FFmpeg's public sample archive and
checked against a pinned SHA-256. It is remuxed with explicit SDR tags, then
the transform output is compared with a matching subtitle-free encode.
"""

from __future__ import annotations

from array import array
import asyncio
import base64
from dataclasses import replace
from datetime import datetime
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import math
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
from urllib.parse import quote, urlsplit
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
URL = "https://samples.ffmpeg.org/sub/PGS/Girl_With_The_Dragon_Tattoo_2:23:56.mkv"
EXPECTED_SHA256 = "833c005bcf596fe2e89560d998edd3213943abe142dcb89bdd179bca95a10afd"
QUALIFICATION_SECONDS = 12

for tool in ("ffmpeg", "ffprobe", "mpv", "xvfb-run", "pactl", "parec"):
    if shutil.which(tool) is None:
        raise SystemExit(f"{tool} is required for this qualification.")

sys.path.insert(0, str(ROOT))
from controller.routing.ffmpeg_executor import execute_ffmpeg_plan, verify_ffmpeg_subtitle_burn_in_transform
from controller.routing.ffmpeg_provider import discover_ffmpeg_build
from controller.routing.formats import Format, MediaType, VideoFormat
from controller.routing.probe import probe_local_file
from controller.routing.transforms import plan_transforms
from controller.media_hls import package_hls_vod


def mpv_command(socket_path: Path, command: list[object], request_id: int) -> dict:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(3)
        connection.connect(str(socket_path))
        connection.sendall((json.dumps({"command": command, "request_id": request_id}) + "\n").encode())
        buffer = b""
        while True:
            chunk = connection.recv(65536)
            if not chunk:
                raise ConnectionError("mpv IPC closed before the command reply")
            buffer += chunk
            while b"\n" in buffer:
                line, buffer = buffer.split(b"\n", 1)
                message = json.loads(line)
                if message.get("request_id") == request_id:
                    return message


def play_hls_virtual_output(playlist: Path, root: Path, *, has_audio: bool) -> dict[str, object]:
    """Play the actual HLS rendition through mpv and a private virtual sink."""
    sink = f"ozma_pgs_hls_{os.getpid()}"
    socket_path = root / "pgs-mpv.sock"
    frame_path = root / "pgs-mpv-frame.png"
    audio_path = root / "pgs-virtual-audio.raw"
    default_before = subprocess.run(
        ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
    ).stdout.strip()
    module = subprocess.run(
        ["pactl", "load-module", "module-null-sink", f"sink_name={sink}",
         "sink_properties=device.description=OzmaPgsHlsVirtual"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    audio_file = audio_path.open("wb")
    capture = None
    player = None
    try:
        if has_audio:
            capture = subprocess.Popen(
                ["parec", f"--device={sink}.monitor", "--format=s16le", "--rate=48000",
                 "--channels=2"], stdin=subprocess.DEVNULL, stdout=audio_file,
                stderr=subprocess.DEVNULL,
            )
        player = subprocess.Popen(
            ["xvfb-run", "-a", "-s", "-screen 0 1280x720x24", "mpv", "--no-config",
             "--vo=x11", "--ao=pulse", f"--audio-device=pulse/{sink}",
             "--really-quiet", "--no-terminal", f"--input-ipc-server={socket_path}",
             str(playlist)],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE, text=True,
        )
        deadline = time.monotonic() + 8
        last_position = None
        advancing = False
        while time.monotonic() < deadline:
            if player.poll() is not None:
                details = player.stderr.read() if player.stderr else ""
                raise RuntimeError(f"mpv exited before HLS playback readback: {details[-800:]}")
            try:
                position_reply = mpv_command(socket_path, ["get_property", "time-pos"], 1)
            except (FileNotFoundError, ConnectionRefusedError, TimeoutError, OSError):
                time.sleep(0.1)
                continue
            position = position_reply.get("data")
            if (
                isinstance(position, (int, float))
                and last_position is not None
                and position > last_position + 0.02
            ):
                advancing = True
            if isinstance(position, (int, float)) and position >= 1.35:
                last_position = float(position)
                if advancing:
                    break
            elif isinstance(position, (int, float)):
                last_position = float(position)
            time.sleep(0.1)
        if last_position is None or not advancing:
            raise RuntimeError("mpv did not advance through the PGS HLS rendition")
        screenshot = mpv_command(socket_path, ["screenshot-to-file", str(frame_path), "video"], 2)
        if screenshot.get("error") != "success":
            raise RuntimeError("mpv could not capture the decoded PGS HLS frame")
        try:
            mpv_command(socket_path, ["quit"], 3)
        except (FileNotFoundError, ConnectionRefusedError, TimeoutError, OSError):
            pass  # The short sample may reach EOF immediately after the frame.
        player.wait(timeout=5)
        if not frame_path.is_file() or frame_path.stat().st_size < 1024:
            raise RuntimeError("mpv HLS playback produced no decoded frame")
        frame = frame_path.read_bytes()
        if not frame.startswith(b"\x89PNG\r\n\x1a\n"):
            raise RuntimeError("mpv HLS frame capture is not PNG")
        width = int.from_bytes(frame[16:20], "big")
        height = int.from_bytes(frame[20:24], "big")
        if (width, height) != (1920, 1080):
            raise RuntimeError(f"Unexpected PGS HLS frame size: {width}x{height}")
        audio_metrics = None
        if has_audio:
            capture.terminate()
            capture.wait(timeout=4)
            audio_file.close()
            raw = audio_path.read_bytes()
            samples = array("h")
            samples.frombytes(raw[:len(raw) - len(raw) % 2])
            rms = math.sqrt(sum(sample * sample for sample in samples) / max(1, len(samples)))
            if len(raw) < 48_000 or rms < 100:
                raise RuntimeError(f"PGS HLS audio capture is silent or too short: RMS={rms:.1f}")
            audio_metrics = {"bytes": len(raw), "rms": round(rms, 2), "sink": sink}
        default_after = subprocess.run(
            ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
        ).stdout.strip()
        if default_after != default_before:
            raise RuntimeError("PGS HLS playback changed the system default audio sink")
        report = {
            "player": "mpv",
            "playlist": "local HLS VOD variant",
            "position_at_frame_seconds": round(last_position, 3),
            "advancing_position_confirmed": True,
            "decoded_frame": {"file": frame_path.name, "width": width, "height": height,
                              "bytes": frame_path.stat().st_size},
            "audio": audio_metrics,
            "system_default_sink_unchanged": True,
        }
        return report
    finally:
        if player is not None and player.poll() is None:
            try:
                mpv_command(socket_path, ["quit"], 99)
                player.wait(timeout=3)
            except Exception:
                player.terminate()
                try:
                    player.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    player.kill()
                    player.wait(timeout=3)
        if capture is not None and capture.poll() is None:
            capture.terminate()
            try:
                capture.wait(timeout=3)
            except subprocess.TimeoutExpired:
                capture.kill()
                capture.wait(timeout=3)
        if not audio_file.closed:
            audio_file.close()
        subprocess.run(["pactl", "unload-module", module],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


KODI_HTTP_PACKAGE_PATHS: list[str] = []


def run_kodi_ssh(host: str, bastion: str, command: str, *, capture: bool = False) -> bytes:
    """Run a narrow, quoted command on the receiver through the configured SSH hop."""
    remote = shlex.join([
        "ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", f"matt@{host}",
        command,
    ])
    result = subprocess.run(
        ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", f"matt@{bastion}", remote],
        check=True, capture_output=True, timeout=20,
    )
    return result.stdout if capture else b""


def play_hls_on_kodi(
    playlist: Path, package_root: Path, web_root: Path, screenshot_destination: Path,
) -> dict[str, object] | None:
    """Read back the same HLS rendition on the configured physical Kodi receiver."""
    from controller.media_router import MediaRouter, MediaRouterConfig

    router = MediaRouter(MediaRouterConfig.from_env())
    if not router.config.kodi_enabled:
        return None
    active = asyncio.run(router._kodi("Player.GetActivePlayers"))
    if active:
        raise RuntimeError("Kodi is already playing; refusing to replace its current item")

    parsed = urlsplit(router.config.kodi_url)
    if not parsed.hostname:
        raise RuntimeError("Configured Kodi origin has no host")
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route_socket:
        route_socket.connect((parsed.hostname, parsed.port or 80))
        bind_host = route_socket.getsockname()[0]

    token = secrets.token_urlsafe(18)
    web_root.mkdir(parents=True, exist_ok=True, mode=0o700)
    served_package = web_root / token
    shutil.copytree(package_root, served_package)
    playlist_relative = playlist.relative_to(package_root)

    http_paths = KODI_HTTP_PACKAGE_PATHS
    http_paths.clear()

    class QuietHandler(SimpleHTTPRequestHandler):
        def __init__(self, *args: object, **kwargs: object) -> None:
            super().__init__(*args, directory=str(web_root), **kwargs)

        def log_message(self, _format: str, *_args: object) -> None:
            pass

        def do_GET(self) -> None:
            # Retain only the package-relative path, never the random URL token.
            path = urlsplit(self.path).path
            prefix = f"/{token}/"
            if path.startswith(prefix):
                http_paths.append(path[len(prefix):])
            super().do_GET()

    class QuietServer(ThreadingHTTPServer):
        def handle_error(self, request: object, client_address: object) -> None:
            # Kodi can cancel a segment request as it stops the short VOD.
            error = sys.exc_info()[1]
            if isinstance(error, (ConnectionResetError, BrokenPipeError, ConnectionAbortedError)):
                return
            super().handle_error(request, client_address)

    server = QuietServer((bind_host, 0), QuietHandler)
    server.daemon_threads = True
    server_thread = threading.Thread(target=server.serve_forever, daemon=True)
    server_thread.start()
    playlist_url = (
        f"http://{bind_host}:{server.server_port}/{quote(token)}/"
        + "/".join(quote(part) for part in playlist_relative.parts)
    )
    screenshot_bastion = os.environ.get("OZMA_KODI_SCREENSHOT_BASTION")
    screenshot_path_before: str | None = None
    screenshot_remote_dir: str | None = None
    screenshot_result: dict[str, object] | None = None
    stage = "open_playlist"
    try:
        if screenshot_bastion:
            parsed_host = parsed.hostname or ""
            if not re.fullmatch(r"[A-Za-z0-9.-]+", parsed_host) or not re.fullmatch(
                r"[A-Za-z0-9.-]+", screenshot_bastion,
            ):
                raise RuntimeError("Kodi screenshot SSH host is invalid")
            screenshot_setting = asyncio.run(router._kodi(
                "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
            ))
            screenshot_path_before = str(screenshot_setting.get("value", ""))
            screenshot_remote_dir = f"/tmp/ozma-pgs-frame-{secrets.token_hex(8)}"
            run_kodi_ssh(parsed_host, screenshot_bastion,
                         f"mkdir -m 700 -p {shlex.quote(screenshot_remote_dir)}")
            stage = "configure_screenshot_capture"
            asyncio.run(router._kodi("Settings.SetSettingValue", {
                "setting": "debug.screenshotpath", "value": screenshot_remote_dir,
            }))
            configured = asyncio.run(router._kodi(
                "Settings.GetSettingValue", {"setting": "debug.screenshotpath"},
            )).get("value")
            if configured != screenshot_remote_dir:
                raise RuntimeError("Kodi screenshot path did not read back")
        stage = "send_player_open"
        asyncio.run(router._kodi("Player.Open", {"item": {"file": playlist_url}}))
        stage = "read_playback_state"
        deadline = time.monotonic() + 60
        player_id = None
        last_position = None
        advancing = False
        matching_playlist_seen = False
        while time.monotonic() < deadline:
            players = asyncio.run(router._kodi("Player.GetActivePlayers"))
            for player in players:
                if player.get("type") != "video":
                    continue
                current = asyncio.run(router._kodi("Player.GetItem", {
                    "playerid": player["playerid"], "properties": ["file"],
                }))
                current_file = str((current.get("item") or {}).get("file") or "")
                observed = urlsplit(current_file.split("|", 1)[0])
                expected = urlsplit(playlist_url)
                if (observed.scheme, observed.netloc, observed.path) != (
                    expected.scheme, expected.netloc, expected.path,
                ):
                    continue
                matching_playlist_seen = True
                props = asyncio.run(router._kodi("Player.GetProperties", {
                    "playerid": player["playerid"], "properties": ["time", "speed"],
                }))
                position = router._seconds_from_kodi_time(props.get("time"))
                if position is not None and last_position is not None and position > last_position + 0.1:
                    advancing = True
                if position is not None and position >= 1.35 and advancing:
                    player_id = player["playerid"]
                    last_position = position
                    break
                if position is not None:
                    last_position = position
            if player_id is not None:
                break
            time.sleep(0.25)
        if player_id is None or last_position is None:
            reason = "no_matching_playlist_player" if not matching_playlist_seen else "no_advancing_position"
            raise RuntimeError(f"Kodi stage read_playback_state failed: {reason}")
        if screenshot_bastion and screenshot_remote_dir:
            stage = "capture_physical_frame"
            fullscreen_activation_error = None
            try:
                asyncio.run(router._kodi("GUI.ActivateWindow", {
                    "window": "fullscreenvideo",
                }))
            except Exception as error:
                fullscreen_activation_error = type(error).__name__
            time.sleep(0.25)
            gui_state = asyncio.run(router._kodi("GUI.GetProperties", {
                "properties": ["currentwindow", "fullscreen"],
            }))
            asyncio.run(router._kodi("Input.ExecuteAction", {"action": "screenshot"}))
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
            if not frame.startswith(b"\x89PNG\r\n\x1a\n") or len(frame) < 1024:
                raise RuntimeError("Kodi screenshot is not a valid PNG frame")
            screenshot_destination.write_bytes(frame)
            screenshot_destination.chmod(0o600)
            screenshot_result = {
                "file": screenshot_destination.name,
                "width": int.from_bytes(frame[16:20], "big"),
                "height": int.from_bytes(frame[20:24], "big"),
                "bytes": len(frame),
                "fullscreen_activation_error": fullscreen_activation_error,
                "gui_state": gui_state,
            }
        return {
            "receiver": "kodilounge Kodi",
            "player_id": player_id,
            "advancing_position_seconds": round(last_position, 3),
            "same_hls_playlist_confirmed": True,
            "audio_track_present": False,
            "http_package_paths_requested": sorted(set(http_paths)),
            "physical_frame_capture": screenshot_result,
        }
    except Exception as error:
        # Exceptions from the Kodi adapter may include the random playlist URL.
        # Preserve only safe stage and exception type in qualification reports.
        if str(error).startswith("Kodi stage "):
            raise
        raise RuntimeError(f"Kodi stage {stage} failed ({type(error).__name__})") from None
    finally:
        try:
            players = asyncio.run(router._kodi("Player.GetActivePlayers"))
            for player in players:
                if player.get("type") != "video":
                    continue
                current = asyncio.run(router._kodi("Player.GetItem", {
                    "playerid": player["playerid"], "properties": ["file"],
                }))
                current_file = str((current.get("item") or {}).get("file") or "")
                if urlsplit(current_file.split("|", 1)[0]).path == urlsplit(playlist_url).path:
                    asyncio.run(router._kodi("Player.Stop", {"playerid": player["playerid"]}))
        finally:
            try:
                if screenshot_path_before is not None:
                    asyncio.run(router._kodi("Settings.SetSettingValue", {
                        "setting": "debug.screenshotpath", "value": screenshot_path_before,
                    }))
                    if screenshot_remote_dir and screenshot_bastion:
                        run_kodi_ssh(
                            parsed.hostname or "", screenshot_bastion,
                            f"rm -rf {shlex.quote(screenshot_remote_dir)}",
                        )
            finally:
                server.shutdown()
                server.server_close()
                server_thread.join(timeout=3)
                shutil.rmtree(served_package, ignore_errors=True)


def decode_gray_frame(path: Path, timestamp: str) -> array:
    result = subprocess.run([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-i", str(path), "-ss", timestamp,
        "-map", "0:v:0", "-frames:v", "1", "-f", "rawvideo",
        "-pix_fmt", "gray", "pipe:1",
    ], check=True, capture_output=True, timeout=30)
    raw = result.stdout
    pixels = array("B")
    pixels.frombytes(raw)
    return pixels


with tempfile.TemporaryDirectory(prefix="ozma-pgs-burn-in-") as temporary:
    root = Path(temporary)
    download = root / "pgs-sample.mkv"
    with urllib.request.urlopen(URL, timeout=30) as response, download.open("xb") as output:
        digest = hashlib.sha256()
        total = 0
        while True:
            block = response.read(64 * 1024)
            if not block:
                break
            total += len(block)
            if total > 2 * 1024**2:
                raise SystemExit("Pinned PGS fixture exceeded its download size bound.")
            digest.update(block)
            output.write(block)
    if digest.hexdigest() != EXPECTED_SHA256:
        raise SystemExit("Downloaded PGS fixture does not match its pinned SHA-256.")

    source = root / "source-sdr.mkv"
    subprocess.run([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-stream_loop", "-1",
        "-i", str(download), "-t", str(QUALIFICATION_SECONDS),
        "-map", "0", "-c", "copy", "-color_primaries", "bt709",
        "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv",
        "-y", str(source),
    ], check=True, timeout=30)
    observed = probe_local_file(source)
    if observed.video is None or len(observed.subtitle_tracks) != 1:
        raise SystemExit("Pinned fixture no longer has one video and one PGS subtitle track.")
    source_hash = hashlib.sha256(source.read_bytes()).hexdigest()
    subtitle = observed.subtitle_tracks[0]
    if subtitle.kind != "image" or subtitle.codec != "hdmv_pgs_subtitle" or subtitle.stream_index is None:
        raise SystemExit("Pinned fixture is not an indexed HDMV PGS image subtitle.")
    if observed.video.hdr is not False:
        raise SystemExit("Fixture remux did not establish explicit SDR evidence.")

    source_format = Format(
        MediaType.video,
        video=observed.video,
        subtitle_tracks=tuple(observed.subtitle_tracks),
        selected_subtitle_stream_index=subtitle.stream_index,
    )
    target_format = Format(
        MediaType.video,
        video=VideoFormat(
            codec="h264", container="mp4", width=observed.video.width,
            height=observed.video.height, framerate=observed.video.framerate,
            bit_depth=8, pixel_format="yuv420p", hdr=False,
        ),
        subtitle_tracks=(),
    )
    build = discover_ffmpeg_build()
    verified = verify_ffmpeg_subtitle_burn_in_transform(
        source, source_format, target_format, quality_loss=0.12,
        estimated_latency_ms=30, inventory=build,
    )
    plan = plan_transforms(
        source_format, target_format, (verified.capability,),
        instance_resource_budgets={build.execution_instance_id: {}},
    )
    burned = root / "burned.mp4"
    result = execute_ffmpeg_plan(plan, source, burned, inventory=build)
    if result.observed.subtitle_tracks:
        raise SystemExit("Image subtitle stream remained in the burned output.")
    baseline = root / "baseline.mp4"
    subprocess.run([
        build.ffmpeg_path, "-hide_banner", "-loglevel", "error", "-i", str(source),
        "-map", "0:v:0", "-c:v", "libx264", "-pix_fmt", "yuv420p",
        "-movflags", "+faststart", "-y", str(baseline),
    ], check=True, timeout=60)
    reference = decode_gray_frame(baseline, "1.35")
    output = decode_gray_frame(burned, "1.35")
    if len(reference) != len(output):
        raise SystemExit("Burn-in changed the reference frame geometry.")
    changed_pixels = sum(abs(left - right) > 10 for left, right in zip(reference, output))
    if changed_pixels < 1000:
        raise SystemExit("Decoded frame did not show the selected PGS subtitle burn-in.")

    hls_root = root / "hls"
    hls_root.mkdir(mode=0o700)
    hls_root.chmod(0o700)
    hls_burned = package_hls_vod(
        source, expected_source_sha256=source_hash, source_revision="pgs-sdr-r1",
        staging_root=hls_root, segment_seconds=2, maximum_variants=1,
        maximum_output_bytes=256 * 1024**2, minimum_free_bytes=0,
        timeout_seconds=300, build=build, subtitle_stream_index=subtitle.stream_index,
    )
    hls_baseline = package_hls_vod(
        source, expected_source_sha256=source_hash, source_revision="pgs-sdr-r1",
        staging_root=hls_root, segment_seconds=2, maximum_variants=1,
        maximum_output_bytes=256 * 1024**2, minimum_free_bytes=0,
        timeout_seconds=300, build=build,
    )
    if hls_burned.subtitle_stream_index != subtitle.stream_index:
        raise SystemExit("HLS package did not retain the selected PGS track identity.")
    hls_reference = decode_gray_frame(hls_baseline.variants[0].playlist, "1.35")
    hls_output = decode_gray_frame(hls_burned.variants[0].playlist, "1.35")
    if len(hls_reference) != len(hls_output):
        raise SystemExit("HLS burn-in changed the reference frame geometry.")
    hls_changed_pixels = sum(
        abs(left - right) > 10 for left, right in zip(hls_reference, hls_output)
    )
    if hls_changed_pixels < 1000:
        raise SystemExit("Decoded HLS frame did not show the selected PGS subtitle burn-in.")

    playback = play_hls_virtual_output(
        hls_burned.variants[0].playlist, root, has_audio=bool(observed.audio_tracks),
    )
    kodi_frame = root / "kodi-physical-frame.png"
    try:
        kodi_playback = play_hls_on_kodi(
            hls_burned.variants[0].playlist, hls_burned.root, root / "web", kodi_frame,
        )
    except Exception as error:
        message = str(error)
        if message.startswith("Kodi stage "):
            stage = message.removeprefix("Kodi stage ").split(" failed", 1)[0]
            reason = message.split(": ", 1)[1] if ": " in message else None
            error_type = message.rsplit("(", 1)[-1].rstrip(")") if reason is None else None
        else:
            stage, reason, error_type = "receiver_or_cleanup", None, type(error).__name__
        kodi_playback = {
            "status": "not_qualified", "stage": stage,
            "reason": reason, "error_type": error_type,
        }
    else:
        if kodi_playback is None:
            kodi_playback = {"status": "not_configured"}
        else:
            kodi_playback["status"] = "passed"
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence" / (
        f"pgs-hls-mpv-virtual-output-{datetime.now().astimezone():%Y-%m-%d}"
    )
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    evidence_dir.chmod(0o700)
    retained_frame = evidence_dir / "decoded-pgs-hls-frame.png"
    shutil.copyfile(root / "pgs-mpv-frame.png", retained_frame)
    retained_frame.chmod(0o600)
    retained_kodi_frame = None
    if kodi_frame.is_file():
        retained_kodi_frame = evidence_dir / kodi_frame.name
        shutil.copyfile(kodi_frame, retained_kodi_frame)
        retained_kodi_frame.chmod(0o600)
    report = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "PGS image subtitle HLS burn-in through mpv virtual output",
        "source_sha256": EXPECTED_SHA256,
        "ffmpeg_revision": build.revision,
        "subtitle": {"stream_index": subtitle.stream_index, "codec": subtitle.codec},
        "qualification_source_duration_seconds": QUALIFICATION_SECONDS,
        "hls_target_height": hls_burned.variants[0].target_height,
        "decoded_hls_frame_changed_pixels_vs_subtitle_free": hls_changed_pixels,
        "virtual_playback": playback,
        "physical_receiver": kodi_playback,
        "physical_receiver_http_package_paths_requested": sorted(set(KODI_HTTP_PACKAGE_PATHS)),
        "physical_receiver_frame": retained_kodi_frame.name if retained_kodi_frame else None,
        "retained_frame": retained_frame.name,
    }
    report_path = evidence_dir / "report.json"
    report_path.write_text(json.dumps(report, indent=2) + "\n")
    report_path.chmod(0o600)

    print(f"FFmpeg revision: {build.revision}")
    print(f"PGS fixture SHA-256: {EXPECTED_SHA256}")
    print(f"Selected subtitle: stream {subtitle.stream_index}, {subtitle.codec}")
    print(f"Output: {result.observed.video.codec} {result.observed.video.width}x{result.observed.video.height}, no subtitle stream")
    print(f"Decoded frame pixels changed against matched encode: {changed_pixels}")
    print(f"HLS rendition: {hls_burned.variants[0].target_height}p, selected image subtitle burned in")
    print(f"Decoded HLS frame pixels changed against subtitle-free rendition: {hls_changed_pixels}")
    print(f"mpv HLS virtual output: {json.dumps(playback, sort_keys=True)}")
    print(f"Kodi receiver result: {json.dumps(kodi_playback, sort_keys=True)}")
    print(f"Protected evidence: {report_path}")
