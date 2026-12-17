#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Qualify a native viewer grant through the configured Kodi receiver."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import sys
import tempfile
import threading
import time
from urllib.parse import urlsplit

import httpx

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "controller"))
sys.path.insert(0, str(ROOT / "scripts"))

from api import build_app
from auth import AuthConfig, create_jwt
from delivery_offers import OfferRequest
from media_index import MediaIndex
from media_library import register_local_library
from media_router import MediaRouter, MediaRouterConfig
from qualify_jellyfin_delta_selectivity import SAMPLE_BYTES, SAMPLE_SHA256, SAMPLE_URL, download_sample
from scenarios import ScenarioManager
from state import AppState
from transport import IdentityKeyPair
import uvicorn


class ContentFetchObserver:
    """Record response headers without wrapping or buffering media bodies."""

    def __init__(self, app, *, observations: list[dict[str, object]], expected_path: str):
        self.app = app
        self.observations = observations
        self.expected_path = expected_path

    async def __call__(self, scope, receive, send):
        if scope.get("type") != "http" or scope.get("path") != self.expected_path:
            await self.app(scope, receive, send)
            return
        headers = {key.lower(): value for key, value in scope.get("headers", [])}
        cookie_header = headers.get(b"cookie", b"")
        record: dict[str, object] = {
            "method": scope.get("method"),
            "range": headers.get(b"range", b"").decode() or None,
            "content_ticket_cookie_present": b"ozma_media_content=" in cookie_header,
        }
        status: int | None = None

        async def observe_send(message):
            nonlocal status
            if message.get("type") == "http.response.start":
                status = int(message["status"])
            await send(message)

        try:
            await self.app(scope, receive, observe_send)
        finally:
            if status is not None:
                record["status"] = status
                self.observations.append(record)


def receiver_route_host(configured_url: str) -> str:
    host = urlsplit(configured_url).hostname
    if not host:
        raise RuntimeError("Configured Kodi receiver URL has no host")
    addresses = sorted({row[4][0] for row in socket.getaddrinfo(host, None, type=socket.SOCK_STREAM)})
    for address in addresses:
        try:
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
                route.connect((address, 9))
                local = route.getsockname()[0]
            if not local.startswith("127."):
                return local
        except OSError:
            continue
    raise RuntimeError("Could not determine a LAN address reachable from the Kodi receiver")


async def kodi_position(router: MediaRouter) -> tuple[float, int] | None:
    players = await router._kodi("Player.GetActivePlayers")
    videos = [player for player in players if player.get("type") == "video"]
    if len(videos) != 1:
        return None
    player_id = int(videos[0]["playerid"])
    properties = await router._kodi("Player.GetProperties", {
        "playerid": player_id, "properties": ["time", "speed"],
    })
    value = properties.get("time") or {}
    seconds = (
        float(value.get("hours", 0)) * 3600
        + float(value.get("minutes", 0)) * 60
        + float(value.get("seconds", 0))
    )
    return seconds, player_id


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--advertise-host", help="LAN address that the Kodi receiver can reach")
    args = parser.parse_args()

    required = ("OZMA_KODI_URL", "OZMA_KODI_USER", "OZMA_KODI_PASSWORD")
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the protected media qualification credentials first.")
    config = MediaRouterConfig.from_env()
    if not config.kodi_enabled:
        raise SystemExit("Kodi credentials are not configured.")
    advertise_host = args.advertise_host or receiver_route_host(config.kodi_url)
    try:
        ip = socket.getaddrinfo(advertise_host, None, type=socket.SOCK_STREAM)[0][4][0]
        if ip.startswith("127."):
            raise ValueError
    except (OSError, ValueError, IndexError):
        raise SystemExit("The advertised controller address must be a reachable LAN address.") from None

    report: dict[str, object] = {
        "checked_at": datetime.now().astimezone().isoformat(),
        "qualification": "viewer-granted native offer through live Kodi receiver",
        "receiver_jsonrpc_version": None,
        "sample_url": SAMPLE_URL,
        "sample_bytes_expected": SAMPLE_BYTES,
        "sample_sha256_expected": SAMPLE_SHA256,
        "content_fetches": [],
        "cleanup": {},
    }
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/kodi-granted-offer-2026-12-15"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    work = Path(tempfile.mkdtemp(prefix="ozma-kodi-granted-offer-"))
    work.chmod(0o700)
    root = work / "media"
    root.mkdir(mode=0o700)
    media_file = root / "Qualification Sample (2010).mp4"
    index: MediaIndex | None = None
    server: uvicorn.Server | None = None
    server_thread: threading.Thread | None = None
    listener: socket.socket | None = None
    router: MediaRouter | None = None
    playback_started = False
    scope = f"qualification:kodi:{os.getpid()}"
    grant_id: str | None = None
    content_path: str | None = None
    failure: str | None = None
    try:
        download_sample(media_file)
        if media_file.stat().st_size != SAMPLE_BYTES or hashlib.sha256(media_file.read_bytes()).hexdigest() != SAMPLE_SHA256:
            raise RuntimeError("Downloaded media did not match its pinned size and digest")
        report["sample_bytes"] = media_file.stat().st_size
        report["sample_sha256"] = SAMPLE_SHA256

        index = MediaIndex(work / "media-index.sqlite")
        os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(root)])
        registered = register_local_library(index, scope, roots=(root,))
        if registered != {"scanned": 1, "offers_published": 1}:
            raise RuntimeError("Temporary source did not publish exactly one ready offer")
        item_id = hashlib.sha256(f"0\0{media_file.name}".encode()).hexdigest()
        work_id = f"asset:ozma-local:{item_id}"
        selected = index.select_delivery_offer(
            OfferRequest(work_id=work_id, principal_scope=scope),
        )
        if selected is None or selected.offer.readiness.value != "ready":
            raise RuntimeError("Temporary test item has no viewer-granted ready offer")
        offer = selected.offer
        grant_id = selected.grant_id
        content_path = f"/api/v1/media/offers/{offer.offer_id}/content"
        report["offer"] = {"offer_id": offer.offer_id, "readiness": offer.readiness.value}

        router_config = MediaRouterConfig.from_env()
        router_config.receiver_content_origin = "pending"
        router = MediaRouter(router_config)
        version = asyncio.run(router._kodi("JSONRPC.Version"))
        report["receiver_jsonrpc_version"] = version.get("version")
        before = asyncio.run(router._kodi("Player.GetActivePlayers"))
        if before:
            raise RuntimeError("Kodi is not idle; refusing to interrupt an existing receiver session")

        state = AppState()
        keypair = IdentityKeyPair.generate()
        principal_user_id = f"qualification-{os.getpid()}"
        app = build_app(
            state, ScenarioManager(work / "scenarios.json", state),
            auth_config=AuthConfig(enabled=True), jwt_keypair=keypair,
            media_router_runtime=(router, principal_user_id),
        )
        app.state.media_catalog_runtime = (index, None, scope, principal_user_id)
        app.state.media_index = index

        app.add_middleware(
            ContentFetchObserver,
            observations=report["content_fetches"], expected_path=content_path,
        )

        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind((ip, 0))
        listener.listen(128)
        port = listener.getsockname()[1]
        origin = f"http://{ip}:{port}"
        router.config.receiver_content_origin = origin
        server = uvicorn.Server(uvicorn.Config(
            app, host=ip, port=port, log_level="error", access_log=False,
            lifespan="off",
        ))
        server_thread = threading.Thread(
            target=lambda: server.run(sockets=[listener]), daemon=True,
        )
        server_thread.start()
        deadline = time.monotonic() + 15
        while not server.started and time.monotonic() < deadline:
            time.sleep(0.05)
        if not server.started:
            raise RuntimeError("Temporary media API did not start")

        viewer_token = create_jwt(keypair, ["read", "write"], expiry_seconds=300,
                                  subject=principal_user_id)
        headers = {"Authorization": f"Bearer {viewer_token}"}
        with httpx.Client(timeout=25, trust_env=False) as client:
            play = client.post(
                f"{origin}/api/v1/media/offers/{offer.offer_id}/play",
                json={"target": "lounge"}, headers=headers,
            )
            if play.status_code != 200 or play.json().get("status") != "playing":
                code = (play.json().get("detail") or {}).get("code")
                raise RuntimeError(f"Kodi did not confirm the granted offer (HTTP {play.status_code}, {code})")
            playback_started = True
            report["playback_receipt"] = play.json().get("evidence")

            deadline = time.monotonic() + 10
            advanced_at = None
            player_id = None
            while time.monotonic() < deadline:
                current = asyncio.run(kodi_position(router))
                if current and current[0] >= 1.0:
                    advanced_at, player_id = current
                    break
                time.sleep(0.25)
            if advanced_at is None or player_id is None:
                raise RuntimeError("Kodi did not report advancing playback after the exact offer readback")
            report["playback_position_seconds"] = advanced_at

            pause = client.post(
                f"{origin}/api/v1/media/control",
                json={"action": "pause", "target": "lounge", "offer_id": offer.offer_id},
                headers=headers,
            )
            if pause.status_code != 200 or pause.json().get("status") != "confirmed":
                raise RuntimeError("Kodi did not confirm pause through the media control API")
            paused_at = asyncio.run(kodi_position(router))
            time.sleep(0.4)
            paused_after = asyncio.run(kodi_position(router))
            if not paused_at or not paused_after or abs(paused_after[0] - paused_at[0]) > 0.25:
                raise RuntimeError("Kodi playback did not remain paused")

            resume = client.post(
                f"{origin}/api/v1/media/control",
                json={"action": "resume", "target": "lounge", "offer_id": offer.offer_id},
                headers=headers,
            )
            if resume.status_code != 200 or resume.json().get("status") != "confirmed":
                raise RuntimeError("Kodi did not confirm resume through the media control API")
            deadline = time.monotonic() + 5
            resumed = None
            while time.monotonic() < deadline:
                resumed = asyncio.run(kodi_position(router))
                if resumed and resumed[0] > paused_after[0] + 0.3:
                    break
                time.sleep(0.2)
            report["resume_position_readback_seconds"] = resumed[0] if resumed else None
            if not resumed or resumed[0] <= paused_after[0] + 0.3:
                raise RuntimeError("Kodi did not advance after resume")
            report["controls"] = {
                "pause_status": pause.status_code,
                "pause_seconds": paused_at[0],
                "paused_readback_seconds": paused_after[0],
                "resume_status": resume.status_code,
                "resume_seconds": resumed[0],
            }

            stop = client.post(
                f"{origin}/api/v1/media/control",
                json={"action": "stop", "target": "lounge", "offer_id": offer.offer_id},
                headers=headers,
            )
            if stop.status_code != 200 or stop.json().get("status") != "stopped":
                raise RuntimeError("Kodi did not confirm stop through the media control API")
            playback_started = False
            report["stop_status"] = stop.status_code

        observed = report["content_fetches"]
        if not observed or not any(entry["status"] in {200, 206} for entry in observed):
            raise RuntimeError("Kodi did not fetch the protected content endpoint successfully")
        report["content_delivery_verified"] = True
        report["cleanup"]["receiver_idle"] = not asyncio.run(router._kodi("Player.GetActivePlayers"))
        if not report["cleanup"]["receiver_idle"]:
            raise RuntimeError("Kodi still has an active player after stop")
    except Exception as exc:
        failure = type(exc).__name__
        report["failure_type"] = failure
        report["failure_message"] = str(exc).split("\n", 1)[0][:240]
    finally:
        if playback_started and router is not None and content_path is not None:
            try:
                players = asyncio.run(router._kodi("Player.GetActivePlayers"))
                for player in players:
                    if player.get("type") != "video":
                        continue
                    current = asyncio.run(router._kodi("Player.GetItem", {
                        "playerid": player["playerid"], "properties": ["file"],
                    }))
                    observed_path = urlsplit(
                        str((current.get("item") or {}).get("file") or "").split("|", 1)[0]
                    ).path
                    if observed_path == content_path:
                        asyncio.run(router._kodi("Player.Stop", {"playerid": player["playerid"]}))
                report["cleanup"]["matching_test_playback_stopped"] = True
            except Exception:
                report["cleanup"]["matching_test_playback_stopped"] = False
        if index is not None and grant_id is not None:
            report["cleanup"]["grant_revoked"] = index.revoke_offer_grant(scope, grant_id)
        if server is not None:
            server.should_exit = True
        if server_thread is not None:
            server_thread.join(timeout=5)
        if listener is not None:
            listener.close()
        if work.exists():
            shutil.rmtree(work)
        report["cleanup"]["temporary_media_removed"] = not media_file.exists()
        report["cleanup"]["temporary_index_removed"] = not (work / "media-index.sqlite").exists()

    report_path = evidence_dir / "report.json"
    report_path.write_text(json.dumps(report, indent=2) + "\n")
    report_path.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={report_path}")
    if failure:
        raise SystemExit(f"Kodi grant qualification failed ({failure}); cleanup and evidence were recorded")
    if (
        not report["cleanup"].get("grant_revoked")
        or not report["cleanup"].get("temporary_media_removed")
        or not report["cleanup"].get("receiver_idle")
    ):
        raise SystemExit("Kodi qualification cleanup did not verify complete")


if __name__ == "__main__":
    main()
