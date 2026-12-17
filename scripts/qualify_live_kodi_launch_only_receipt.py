#!/usr/bin/env python3
"""Qualify a live Kodi launch-only receipt through the catalogue contract.

The temporary catalogue delegates to the configured Kodi receiver. Its play
reply reports command acceptance only; the provider catalogue path must return
LAUNCHED, never FULFILLED. Playback is stopped immediately after the receipt so
this check does not leave media playing.
"""

from __future__ import annotations

import asyncio
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.intent_fulfillment import Status
from controller.media_router import MediaRouter, MediaRouterConfig
from controller.voice_catalog import Catalog, Receiver, play_catalog_movie


SOURCE = "https://download.blender.org/durian/trailer/sintel_trailer-480p.mp4"
SUBJECT = "qualification:sintel-launch-only"
DESTINATION = "lounge"
EVIDENCE_DIR = Path.home() / ".config/ozma/media-qualification/evidence"


def run(awaitable):
    return asyncio.run(awaitable)


def main() -> None:
    config = MediaRouterConfig.from_env()
    if not config.kodi_enabled:
        raise SystemExit("Load the private qualification credentials with Kodi enabled.")
    fixture = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if fixture.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Credential fixture permissions are not 0600")

    router = MediaRouter(config)
    active_before = run(router._kodi("Player.GetActivePlayers"))
    if active_before:
        raise RuntimeError("Kodi is active; refusing to interrupt existing playback")

    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "live Kodi receiver launch-only receipt through catalogue playback contract",
        "receiver": "configured lounge Kodi",
        "receiver_version": None,
        "source": SOURCE,
        "receipt_status": None,
        "catalogue_result": None,
        "playback_verified_by_catalogue": False,
        "cleanup": {},
    }
    play_response: dict[str, object] = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            return

        def do_POST(self) -> None:
            nonlocal play_response
            length = int(self.headers.get("Content-Length", "0"))
            if length > 65536:
                self.send_error(413)
                return
            try:
                request = json.loads(self.rfile.read(length))
                if self.path == "/catalog/search":
                    result = {
                        "offers": [{
                            "subject": SUBJECT,
                            "title": "Sintel launch-only qualification",
                            "destination": DESTINATION,
                            "reference": SOURCE,
                            "entitlement": "included",
                            "codec": "h264",
                            "width": 854,
                            "height": 480,
                        }]
                    }
                elif self.path == "/catalog/play":
                    if (
                        request.get("subject") != SUBJECT
                        or request.get("destination") != DESTINATION
                        or request.get("reference") != SOURCE
                    ):
                        self.send_error(400)
                        return
                    accepted = run(router._kodi("Player.Open", {
                        "item": {"file": SOURCE},
                    }))
                    if accepted != "OK":
                        self.send_error(502)
                        return
                    play_response = {"command_accepted": True}
                    result = {
                        "status": "launched",
                        "subject": SUBJECT,
                        "destination": DESTINATION,
                    }
                else:
                    self.send_error(404)
                    return
                body = json.dumps(result).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            except (ValueError, KeyError, TypeError, RuntimeError):
                self.send_error(500)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        endpoint = f"http://127.0.0.1:{server.server_port}/catalog"
        catalog = Catalog(provider="qualification", endpoint=endpoint, destinations=[DESTINATION])
        result = run(play_catalog_movie(
            "Sintel launch-only qualification",
            [catalog],
            source=None,
            destination=DESTINATION,
            receiver=Receiver(codecs={"h264"}, max_width=1920, max_height=1080),
        ))
        report["catalogue_result"] = result.status.value
        report["catalogue_message"] = result.message
        report["receiver_launch_command"] = play_response
        if not play_response or result.status is not Status.LAUNCHED:
            raise RuntimeError(f"Expected only a live launch receipt, got {result.status.value}")
        report["receipt_status"] = "launched"
        report["playback_verified_by_catalogue"] = False
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)
        cleanup: dict[str, object] = {}
        try:
            deadline = time.monotonic() + 10
            active = []
            qualification_player = None
            while time.monotonic() < deadline:
                active = run(router._kodi("Player.GetActivePlayers"))
                if active:
                    matches = []
                    for player in active:
                        item = run(router._kodi("Player.GetItem", {
                            "playerid": player["playerid"],
                        })).get("item", {})
                        if item.get("label") == "sintel_trailer-480p.mp4":
                            matches.append((player, item))
                    if len(matches) != 1 or len(active) != 1:
                        raise RuntimeError(
                            "Kodi did not show exactly the qualification Sintel item; "
                            "refusing to stop an unrelated player"
                        )
                    qualification_player = matches[0]
                    break
                time.sleep(0.25)
            cleanup["active_players_before_stop"] = len(active)
            if qualification_player:
                player, item = qualification_player
                cleanup["receiver_item_label"] = item.get("label")
                cleanup["receiver_media_type"] = item.get("type")
                run(router._kodi("Player.Stop", {"playerid": player["playerid"]}))
            deadline = time.monotonic() + 10
            remaining = run(router._kodi("Player.GetActivePlayers"))
            while remaining and time.monotonic() < deadline:
                time.sleep(0.25)
                remaining = run(router._kodi("Player.GetActivePlayers"))
            cleanup["active_players_after_stop"] = len(remaining)
            if remaining:
                raise RuntimeError("Kodi remained active after launch-only cleanup")
            version = run(router._kodi("Application.GetProperties", {"properties": ["version"]}))
            report["receiver_version"] = version.get("version")
        finally:
            report["cleanup"] = cleanup
            EVIDENCE_DIR.mkdir(parents=True, exist_ok=True, mode=0o700)
            evidence = EVIDENCE_DIR / "live-kodi-launch-only-receipt-2026-12-15.json"
            evidence.write_text(json.dumps(report, indent=2) + "\n")
            evidence.chmod(0o600)
            print(json.dumps(report, indent=2))
            print(f"protected_evidence={evidence}")


if __name__ == "__main__":
    main()
