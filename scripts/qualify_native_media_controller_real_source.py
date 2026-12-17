#!/usr/bin/env python3
"""Qualify a real grant-backed native offer through controller and virtual A/V outputs."""

from __future__ import annotations

import argparse
import array
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "controller"))

from api import build_app
from auth import AuthConfig, create_jwt
from delivery_offers import OfferRequest
from media_index import MediaIndex
from media_library import register_local_library
from scenarios import ScenarioManager
from state import AppState
from transport import IdentityKeyPair
from users import UserManager
import uvicorn


SAMPLE_URL = "https://download.blender.org/durian/trailer/sintel_trailer-480p.mp4"
SAMPLE_SHA256 = "b670602fa00934ca27c4351bb0efe7ea7a07fae57284e44226025eeed7c51254"
SAMPLE_SIZE = 4_372_373
SCOPE = "qualification:native-real-source"


def request(url: str, token: str, *, headers: dict[str, str] | None = None):
    request_headers = {"Authorization": f"Bearer {token}"}
    if headers:
        request_headers.update(headers)
    try:
        with urlopen(Request(url, headers=request_headers), timeout=30) as response:
            return response.status, response.headers, response.read()
    except HTTPError as exc:
        return exc.code, exc.headers, exc.read()


def mpv_command(stream, command: list[object], request_id: int) -> dict:
    stream.write((json.dumps({"command": command, "request_id": request_id}) + "\n").encode())
    while True:
        response = json.loads(stream.readline())
        if response.get("request_id") == request_id:
            if response.get("error") != "success":
                raise RuntimeError(f"mpv command failed: {command[0]}")
            return response


def qualify_playback(origin: str, content_url: str, token: str, work: Path) -> dict:
    sink = "ozma_real_grant_virtual"
    prior_default = subprocess.run(
        ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
    ).stdout.strip()
    module = subprocess.run(
        ["pactl", "load-module", "module-null-sink", f"sink_name={sink}",
         "sink_properties=device.description=OzmaRealGrantVirtual"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    audio_path = work / "virtual-audio.raw"
    frame_path = work / "decoded-frame.png"
    ipc_path = work / "mpv.sock"
    capture = None
    player = None
    try:
        sinks = subprocess.run(
            ["pactl", "list", "short", "sinks"], check=True,
            capture_output=True, text=True,
        ).stdout
        if not any(line.split()[1:2] == [sink] for line in sinks.splitlines()):
            raise RuntimeError("PipeWire did not expose the temporary virtual sink")
        capture = subprocess.Popen(
            ["parec", f"--device={sink}.monitor", "--format=s16le", "--rate=48000",
             "--channels=2"], stdout=audio_path.open("wb"), stderr=subprocess.DEVNULL,
        )
        player_url = origin + content_url
        player = subprocess.Popen([
            "xvfb-run", "-a", "-s", "-screen 0 1280x720x24", "mpv", "--no-config",
            "--vo=x11", "--ao=pulse", f"--audio-device=pulse/{sink}", "--really-quiet",
            "--no-terminal", f"--input-ipc-server={ipc_path}",
            f"--http-header-fields=Authorization: Bearer {token}", player_url,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
        env={**os.environ, "DISPLAY": os.environ.get("DISPLAY", "")})
        deadline = time.monotonic() + 15
        ipc = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        ipc.settimeout(5)
        while time.monotonic() < deadline:
            if player.poll() is not None:
                raise RuntimeError("mpv exited before playback began")
            try:
                ipc.connect(str(ipc_path))
                break
            except (FileNotFoundError, ConnectionRefusedError):
                time.sleep(0.05)
        else:
            raise RuntimeError("mpv IPC socket did not become ready")
        stream = ipc.makefile("rwb", buffering=0)
        time.sleep(2)
        mpv_command(stream, ["screenshot-to-file", str(frame_path), "video"], 1)
        mpv_command(stream, ["seek", 8.0, "absolute+exact"], 2)
        deadline = time.monotonic() + 15
        position = None
        while time.monotonic() < deadline:
            position = mpv_command(stream, ["get_property", "time-pos"], 3).get("data")
            if isinstance(position, (int, float)) and 7.8 <= position <= 8.3:
                break
            time.sleep(0.1)
        if not isinstance(position, (int, float)) or not 7.8 <= position <= 8.3:
            raise RuntimeError(f"mpv did not seek near eight seconds: {position}")
        mpv_command(stream, ["set_property", "pause", True], 4)
        paused = mpv_command(stream, ["get_property", "time-pos"], 5).get("data")
        time.sleep(0.35)
        paused_after = mpv_command(stream, ["get_property", "time-pos"], 6).get("data")
        if not isinstance(paused_after, (int, float)) or abs(paused_after - paused) > 0.2:
            raise RuntimeError("mpv position moved while paused")
        mpv_command(stream, ["set_property", "pause", False], 7)
        deadline = time.monotonic() + 10
        resumed = paused_after
        while time.monotonic() < deadline:
            resumed = mpv_command(stream, ["get_property", "time-pos"], 8).get("data")
            if isinstance(resumed, (int, float)) and resumed > paused_after + 0.4:
                break
            time.sleep(0.1)
        if not isinstance(resumed, (int, float)) or resumed <= paused_after + 0.4:
            raise RuntimeError("mpv did not advance after resume")
        # Keep the decoded audio active long enough to capture a non-silent
        # section of the short public trailer after the pause/resume check.
        time.sleep(5)
        resumed = mpv_command(stream, ["get_property", "time-pos"], 10).get("data")
        if not isinstance(resumed, (int, float)) or resumed < 13.0:
            raise RuntimeError("mpv did not sustain playback after resume")
        mpv_command(stream, ["quit"], 11)
        player.wait(timeout=10)
        stream.close()
        ipc.close()
        capture.terminate()
        capture.wait(timeout=5)
        raw = audio_path.read_bytes()
        samples = array.array("h")
        samples.frombytes(raw[:len(raw) - len(raw) % 2])
        if not samples:
            raise RuntimeError("virtual audio capture is empty")
        rms = math.sqrt(sum(sample * sample for sample in samples) / len(samples))
        if rms < 100:
            raise RuntimeError(f"virtual audio signal is too quiet: RMS={rms:.1f}")
        if not frame_path.is_file() or frame_path.stat().st_size < 1024:
            raise RuntimeError("mpv did not capture a decoded video frame")
        frame = frame_path.read_bytes()
        if not frame.startswith(b"\x89PNG\r\n\x1a\n"):
            raise RuntimeError("mpv frame capture is not a PNG image")
        width, height = struct.unpack(">II", frame[16:24])
        if width != 854 or height != 480:
            raise RuntimeError(f"unexpected decoded frame dimensions: {width}x{height}")
        default_after = subprocess.run(
            ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
        ).stdout.strip()
        if prior_default != default_after:
            raise RuntimeError("qualification changed the system default audio sink")
        return {
            "player": "mpv",
            "virtual_video_frame": {"width": width, "height": height, "bytes": frame_path.stat().st_size},
            "virtual_audio": {"capture_bytes": len(raw), "rms": round(rms, 2), "sink": sink},
            "controls": {"seek_seconds": round(float(position), 2), "pause_readback_seconds": round(float(paused_after), 2), "resume_readback_seconds": round(float(resumed), 2)},
            "system_default_sink_unchanged": prior_default == default_after,
        }
    finally:
        if player is not None and player.poll() is None:
            player.terminate()
            try:
                player.wait(timeout=5)
            except subprocess.TimeoutExpired:
                player.kill()
                player.wait()
        if capture is not None and capture.poll() is None:
            capture.terminate()
            try:
                capture.wait(timeout=5)
            except subprocess.TimeoutExpired:
                capture.kill()
                capture.wait()
        subprocess.run(["pactl", "unload-module", module], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def main(argv: list[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args(argv)
    for tool in ("ffprobe", "mpv", "xvfb-run", "pactl", "parec"):
        if shutil.which(tool) is None:
            raise SystemExit(f"Required tool is missing: {tool}")
    report: dict[str, object] = {
        "sample_url": SAMPLE_URL,
        "expected_bytes": SAMPLE_SIZE,
        "expected_sha256": SAMPLE_SHA256,
        "source_provider": "ozma-local",
        "api_path": "production FastAPI offer-selection and content handlers",
        "cleanup": {},
    }
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/native-real-controller-delivery-2026-12-15"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    with tempfile.TemporaryDirectory(prefix="ozma-real-native-delivery-") as temporary:
        work = Path(temporary)
        work.chmod(0o700)
        root = work / "media"
        root.mkdir(mode=0o700)
        media = root / "Sintel Trailer (2010).mp4"
        digest = hashlib.sha256()
        size = 0
        with urlopen(SAMPLE_URL, timeout=60) as response, media.open("wb") as output:
            while block := response.read(1024 * 1024):
                output.write(block)
                digest.update(block)
                size += len(block)
        media.chmod(0o600)
        report["sample_bytes"] = size
        report["sample_sha256"] = digest.hexdigest()
        if size != SAMPLE_SIZE or digest.hexdigest() != SAMPLE_SHA256:
            raise RuntimeError("Downloaded qualification media did not match the verified sample")
        probe = json.loads(subprocess.run(
            ["ffprobe", "-v", "error", "-show_entries",
             "stream=codec_type,codec_name,width,height", "-show_entries", "format=duration",
             "-of", "json", str(media)], check=True, capture_output=True, text=True,
        ).stdout)
        report["probe"] = {
            "streams": probe.get("streams", []), "duration_seconds": float(probe["format"]["duration"]),
        }
        index = MediaIndex(work / "media-index.sqlite")
        scope = SCOPE
        os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(root)])
        scan = register_local_library(index, scope, roots=(root,))
        if scan != {"scanned": 1, "offers_published": 1}:
            raise RuntimeError(f"local registration did not publish one item and offer: {scan}")
        item_id = hashlib.sha256(f"0\0{media.name}".encode()).hexdigest()
        work_id = f"asset:ozma-local:{item_id}"
        authorized = index.select_delivery_offer(
            OfferRequest(work_id=work_id, principal_scope=scope),
        )
        if authorized is None:
            raise RuntimeError("registered media did not produce a selectable playback grant")
        offer = authorized.offer
        grant_id = authorized.grant_id
        report["registered"] = {
            "provider": offer.provider, "work_id": offer.work_id,
            "offer_id": offer.offer_id, "grant_id": grant_id,
            "readiness": offer.readiness.value,
        }

        users = UserManager(work / "users.json")
        user = users.create_user("native-qualification", "Native Media Qualification", "temporary-only-password", role="member")
        keypair = IdentityKeyPair.generate()
        state = AppState()
        app = build_app(
            state, ScenarioManager(work / "scenarios.json", state),
            auth_config=AuthConfig(enabled=True), user_manager=users, jwt_keypair=keypair,
        )
        app.state.media_catalog_runtime = (index, None, scope, user.id)
        app.state.media_index = index
        delivery_observations: list[tuple[str | None, int]] = []

        async def observe_delivery(request, call_next):
            response = await call_next(request)
            if request.url.path.endswith("/content"):
                delivery_observations.append((request.headers.get("range"), response.status_code))
            return response

        app.middleware("http")(observe_delivery)
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(128)
        port = listener.getsockname()[1]
        server = uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=port,
                                               log_level="error", lifespan="off"))
        server_thread = threading.Thread(target=lambda: server.run(sockets=[listener]), daemon=True)
        server_thread.start()
        deadline = time.monotonic() + 15
        while not server.started and time.monotonic() < deadline:
            time.sleep(0.05)
        if not server.started:
            raise RuntimeError("loopback controller did not start")
        origin = f"http://127.0.0.1:{port}"
        token = create_jwt(keypair, ["read"], subject=user.id)
        other_token = create_jwt(keypair, ["read"], subject="qualification-other-viewer")
        try:
            selection_status, _, selection_body = request(
                origin + "/api/v1/media/offers/select?" + urlencode({"work_id": work_id}), token,
            )
            if selection_status != 200:
                raise RuntimeError(f"offer selection failed: HTTP {selection_status}")
            selection = json.loads(selection_body)
            if (selection.get("offer", {}).get("offer_id") != offer.offer_id
                    or selection.get("readiness") != "ready"):
                raise RuntimeError("controller selected a different or unready offer")
            range_status, range_headers, range_body = request(
                origin + selection["content_url"], token, headers={"Range": "bytes=0-1023"},
            )
            if range_status != 206 or len(range_body) != 1024 or range_body != media.read_bytes()[:1024]:
                raise RuntimeError(f"authorized content range failed: HTTP {range_status}")
            report["api"] = {
                "offer_selection_status": selection_status,
                "offer_readiness": selection["readiness"],
                "provider": selection["offer"]["provider"],
                "range_status": range_status,
                "range_content_range": range_headers.get("Content-Range"),
                "range_bytes_match_source": True,
            }
            denied_status, _, _ = request(
                origin + selection["content_url"], other_token,
                headers={"Range": "bytes=0-1023"},
            )
            if denied_status != 403:
                raise RuntimeError(f"unbound viewer was not denied: HTTP {denied_status}")
            report["api"]["unbound_viewer_status"] = denied_status
            report["playback"] = qualify_playback(origin, selection["content_url"], token, work)
            capture_manifest = {}
            for name, artifact in (
                ("decoded_frame", work / "decoded-frame.png"),
                ("virtual_audio", work / "virtual-audio.raw"),
            ):
                retained = evidence_dir / artifact.name
                shutil.copyfile(artifact, retained)
                retained.chmod(0o600)
                capture_manifest[name] = {
                    "file": retained.name,
                    "bytes": retained.stat().st_size,
                    "sha256": hashlib.sha256(retained.read_bytes()).hexdigest(),
                }
            report["playback"]["retained_captures"] = capture_manifest
            ranged_playback = [
                {"range": value, "status": status}
                for value, status in delivery_observations
                if value is not None and status == 206
            ]
            if not ranged_playback:
                raise RuntimeError(
                    f"mpv did not deliver through an observed HTTP 206 range: {delivery_observations}"
                )
            report["playback"]["controller_observed_range_responses"] = ranged_playback
            report["playback"]["http_range_observed_by_controller"] = True
            if not index.revoke_offer_grant(scope, grant_id):
                raise RuntimeError("playback grant could not be revoked")
            revoked_status, _, _ = request(
                origin + selection["content_url"], token,
                headers={"Range": "bytes=0-1023"},
            )
            if revoked_status != 404:
                raise RuntimeError(f"revoked grant still served content: HTTP {revoked_status}")
            report["cleanup"] = {
                "grant_revoked": True, "post_revocation_content_status": revoked_status,
                "temporary_media_removed": True, "temporary_index_removed": True,
            }
        finally:
            server.should_exit = True
            server_thread.join(timeout=5)
            listener.close()
    evidence = evidence_dir / "report.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n")
    evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={evidence}")


if __name__ == "__main__":
    main()
