#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Exercise a fresh Seerr watch through Kodi launch or verified-playback receipts.

Radarr automatic search is disabled only while the test request is submitted,
then restored immediately. The official Blender Big Buck Bunny sample is
manually staged in the isolated Jellyfin qualification library. A temporary,
single-file HTTP endpoint lets the configured Kodi receiver open that exact
sample. The default launch-only receipt leaves acquisition imported; the
optional playing receipt waits for exact-item readback and advancing position
before it can advance acquisition to playable. All temporary state is removed.
"""

from __future__ import annotations

import asyncio
from datetime import datetime
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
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
import uuid
import zipfile

import requests

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.media_acquisition import AcquisitionState
from controller.media_acquisition_runtime import configured_runtime
from controller.media_router import MediaRouter, MediaRouterConfig
from controller.voice_seerr import Movie, Seerr
from controller.voice_terminal import (
    JellyfinConfig, SeerrConfig, VoiceConfig, pending_for, resume_movie_watches,
)
from controller.voice_catalog import Catalog, Receiver

from qualify_jellyfin_delta_selectivity import (
    AUTH_SCHEME, LIBRARY_ROOT, auth_viewer, refresh_library,
    remove_exact_item, viewer_items,
)


TMDB_ID = 10378
TITLE = "Big Buck Bunny"
ARCHIVE_URL = (
    "https://download.blender.org/peach/bigbuckbunny_movies/"
    "BigBuckBunny_320x180.mp4.zip"
)
ARCHIVE_BYTES = 64_657_225
MEDIA_BYTES = 64_657_027
MEDIA_NAME = "BigBuckBunny_320x180.mp4"
EVIDENCE = Path.home() / ".config/ozma/media-qualification/evidence"


def request_json(method: str, url: str, headers: dict, **kwargs):
    response = requests.request(method, url, headers=headers, timeout=20, **kwargs)
    response.raise_for_status()
    if response.content:
        return response.json(), response.status_code
    return {}, response.status_code


def set_radarr_prevent_search(
    origin: str, headers: dict, instance_id: int, original: dict,
    enabled: bool,
) -> bool:
    current = {key: value for key, value in original.items() if key != "id"}
    current["preventSearch"] = enabled
    _, status = request_json(
        "PUT", f"{origin}/api/v1/settings/radarr/{instance_id}", headers,
        json=current,
    )
    rows, _ = request_json("GET", origin + "/api/v1/settings/radarr", headers)
    matches = [row for row in rows if str(row.get("id")) == str(instance_id)]
    if len(matches) != 1 or matches[0].get("preventSearch") is not enabled:
        raise RuntimeError("Seerr Radarr preventSearch readback did not match the requested value")
    return status == 200


def stage_blender_sample(destination: Path) -> dict[str, object]:
    archive_fd, archive_name = tempfile.mkstemp(prefix="ozma-bbb-", suffix=".zip")
    os.close(archive_fd)
    archive = Path(archive_name)
    try:
        digest = sha256()
        total = 0
        with requests.get(ARCHIVE_URL, stream=True, timeout=60) as response:
            response.raise_for_status()
            with archive.open("wb") as output:
                for block in response.iter_content(1024 * 1024):
                    if block:
                        output.write(block)
                        digest.update(block)
                        total += len(block)
        if total != ARCHIVE_BYTES:
            raise RuntimeError("Blender sample archive size changed from its pinned value")
        destination.parent.mkdir(parents=True, exist_ok=False, mode=0o700)
        with zipfile.ZipFile(archive) as zipped:
            matches = [entry for entry in zipped.infolist() if Path(entry.filename).name == MEDIA_NAME]
            if len(matches) != 1 or matches[0].file_size != MEDIA_BYTES:
                raise RuntimeError("Blender archive did not contain the pinned MP4 member")
            with zipped.open(matches[0]) as source, destination.open("wb") as output:
                shutil.copyfileobj(source, output)
        destination.chmod(0o600)
        movie = destination.with_suffix(".nfo")
        import xml.etree.ElementTree as ET
        root = ET.Element("movie")
        ET.SubElement(root, "title").text = TITLE
        ET.SubElement(root, "originaltitle").text = TITLE
        ET.SubElement(root, "year").text = "2008"
        ET.SubElement(root, "tmdbid").text = str(TMDB_ID)
        ET.SubElement(root, "uniqueid", {"type": "tmdb", "default": "true"}).text = str(TMDB_ID)
        ET.ElementTree(root).write(movie, encoding="utf-8", xml_declaration=True)
        movie.chmod(0o600)
        return {
            "archive_bytes": total,
            "archive_sha256": digest.hexdigest(),
            "media_bytes": destination.stat().st_size,
            "media_sha256": sha256(destination.read_bytes()).hexdigest(),
        }
    finally:
        archive.unlink(missing_ok=True)


class OneFileServer:
    """Serve only one staged movie to the configured Kodi host."""

    def __init__(self, media: Path, kodi_host: str) -> None:
        self.media = media
        self.kodi_ip = socket.gethostbyname(kodi_host)
        route = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            route.connect((self.kodi_ip, 9))
            bind_ip = route.getsockname()[0]
        finally:
            route.close()
        self.nonce = uuid.uuid4().hex
        self.path = f"/{self.nonce}/{MEDIA_NAME}"
        self.request_count = 0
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
                start, end = 0, size - 1
                code = 200
                range_header = self.headers.get("Range")
                if range_header:
                    try:
                        unit, value = range_header.split("=", 1)
                        if unit != "bytes":
                            raise ValueError
                        first, last = value.split("-", 1)
                        start = int(first or 0)
                        end = min(int(last), size - 1) if last else size - 1
                        if start < 0 or end < start or start >= size:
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
                with owner.lock:
                    owner.request_count += 1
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
                            with owner.lock:
                                owner.bytes_sent += len(block)
                except (BrokenPipeError, ConnectionResetError):
                    return

            def do_HEAD(self) -> None:
                self._send_file(False)

            def do_GET(self) -> None:
                self._send_file(True)

        self.lock = threading.Lock()
        self.server = ThreadingHTTPServer((bind_ip, 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.url = f"http://{bind_ip}:{self.server.server_port}{self.path}"

    def start(self) -> None:
        self.thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)


class QualificationCatalogServer:
    """Expose one exact TMDB offer and return Kodi's observed playback level."""

    def __init__(self, kodi: MediaRouter, receipt_mode: str) -> None:
        self.kodi = kodi
        self.receipt_mode = receipt_mode
        self.playback_position_seconds: float | None = None
        self.playback_verified = False
        self.source_url: str | None = None
        self.play_calls = 0
        self.search_calls = 0
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, _format: str, *_args: object) -> None:
                return

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                if length > 65536:
                    self.send_error(413)
                    return
                try:
                    request = json.loads(self.rfile.read(length))
                    if self.path == "/catalog/search":
                        owner.search_calls += 1
                        result = {"offers": [{
                            "subject": f"tmdb:{TMDB_ID}", "title": TITLE,
                            "destination": "virtual-display", "reference": "qualification-bbb",
                            "entitlement": "included", "codec": "h264", "width": 320, "height": 180,
                        }]}
                    elif self.path == "/catalog/play":
                        if (
                            request.get("subject") != f"tmdb:{TMDB_ID}"
                            or request.get("destination") != "virtual-display"
                            or request.get("reference") != "qualification-bbb"
                            or owner.source_url is None
                        ):
                            self.send_error(400)
                            return
                        accepted = asyncio.run(owner.kodi._kodi(
                            "Player.Open", {"item": {"file": owner.source_url}},
                        ))
                        if accepted != "OK":
                            self.send_error(502)
                            return
                        owner.play_calls += 1
                        if owner.receipt_mode == "playing":
                            deadline = time.monotonic() + 30
                            previous_position: float | None = None
                            advancing = False
                            observed_position = 0.0
                            observed_label = None
                            while time.monotonic() < deadline:
                                players = asyncio.run(owner.kodi._kodi("Player.GetActivePlayers"))
                                if len(players) == 1 and players[0].get("type") == "video":
                                    player_id = players[0]["playerid"]
                                    item = asyncio.run(owner.kodi._kodi(
                                        "Player.GetItem", {"playerid": player_id},
                                    )).get("item", {})
                                    observed_label = item.get("label")
                                    if observed_label != MEDIA_NAME:
                                        break
                                    properties = asyncio.run(owner.kodi._kodi(
                                        "Player.GetProperties", {
                                            "playerid": player_id,
                                            "properties": ["time", "speed"],
                                        },
                                    ))
                                    value = properties.get("time") or {}
                                    observed_position = float(
                                        value.get("hours", 0) * 3600
                                        + value.get("minutes", 0) * 60
                                        + value.get("seconds", 0)
                                    )
                                    if previous_position is not None and observed_position > previous_position:
                                        advancing = True
                                    previous_position = observed_position
                                    if advancing and observed_position >= 3 and properties.get("speed") == 1:
                                        break
                                elif players:
                                    break
                                time.sleep(0.25)
                            if not advancing or observed_position < 3 or observed_label != MEDIA_NAME:
                                self.send_error(504, "Kodi playback did not advance on the exact qualification item")
                                return
                            owner.playback_position_seconds = observed_position
                            owner.playback_verified = True
                            receipt = "playing"
                        else:
                            receipt = "launched"
                        result = {
                            "status": receipt, "subject": f"tmdb:{TMDB_ID}",
                            "destination": "virtual-display",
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
                    self.send_error(400)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.endpoint = f"http://127.0.0.1:{self.server.server_port}/catalog"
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


async def main_async() -> dict[str, object]:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD", "OZMA_SEERR_URL",
        "OZMA_SEERR_API_KEY", "OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID",
        "OZMA_SEERR_REQUEST_SERVER_ID", "OZMA_SEERR_REQUEST_PROFILE_ID",
        "OZMA_SEERR_REQUEST_ROOT_FOLDER", "OZMA_KODI_URL", "OZMA_KODI_USER",
        "OZMA_KODI_PASSWORD", "OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private Seerr/Jellyfin/Kodi qualification credentials.")
    credential_file = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if credential_file.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Credential fixture permissions are not 0600")
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("The isolated qualification library must be empty")

    jellyfin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    seerr_origin = os.environ["OZMA_SEERR_URL"].rstrip("/")
    seerr_user_id = int(os.environ["OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID"])
    jellyfin_user_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    admin_headers = {
        "Authorization": AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"',
    }
    seerr_headers = {"X-Api-Key": os.environ["OZMA_SEERR_API_KEY"]}
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "live Seerr continuation through the production Jellyfin catalogue route",
        "tmdb_id": TMDB_ID,
        "sample_url": ARCHIVE_URL,
        "radarr_prevent_search": {},
        "cleanup": {},
    }
    viewer_token = auth_viewer(
        jellyfin, os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    viewer_auth = {"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'}
    viewer_me = requests.get(jellyfin + "/Users/Me", headers=viewer_auth, timeout=20)
    viewer_me.raise_for_status()
    if viewer_me.json().get("Id") != jellyfin_user_id:
        raise RuntimeError("Qualification viewer does not match the configured Jellyfin identity")

    seerr_client = Seerr(
        seerr_origin,
        os.environ["OZMA_SEERR_API_KEY"],
        seerr_user_id,
        request_server_id=int(os.environ["OZMA_SEERR_REQUEST_SERVER_ID"]),
        request_profile_id=int(os.environ["OZMA_SEERR_REQUEST_PROFILE_ID"]),
        request_root_folder=os.environ["OZMA_SEERR_REQUEST_ROOT_FOLDER"],
    )
    movie = Movie(TMDB_ID, TITLE, "2008")
    status, already_requested = await seerr_client.status(movie)
    report["seerr_preflight_status"] = status
    if already_requested:
        raise RuntimeError("Seerr already has an active request or available media for Big Buck Bunny")
    metadata, _ = request_json(
        "GET", f"{seerr_origin}/api/v1/movie/{TMDB_ID}", seerr_headers,
    )
    media_info = metadata.get("mediaInfo") or {}
    if media_info.get("requests"):
        raise RuntimeError("Seerr has historical or other-user Big Buck Bunny requests; refusing shared media cleanup")

    existing_items = viewer_items(jellyfin, viewer_token, jellyfin_user_id, TITLE)
    if existing_items:
        raise RuntimeError("Jellyfin already contains a viewer-visible Big Buck Bunny item")
    admin_query = requests.get(
        jellyfin + "/Items", headers=admin_headers,
        params={"Recursive": "true", "SearchTerm": TITLE, "IncludeItemTypes": "Movie",
                "Limit": 20, "Fields": "Path,ProviderIds"}, timeout=20,
    )
    admin_query.raise_for_status()
    if any(
        item.get("Name") == TITLE
        or str((item.get("ProviderIds") or {}).get("Tmdb")) == str(TMDB_ID)
        for item in admin_query.json().get("Items", [])
    ):
        raise RuntimeError("Jellyfin already contains Big Buck Bunny; refusing duplicate media staging")
    kodi = MediaRouter(MediaRouterConfig.from_env())
    if await kodi._kodi("Player.GetActivePlayers"):
        raise RuntimeError("Kodi is active; refusing to interrupt existing playback")
    receipt_mode = os.environ.get("OZMA_MEDIA_QUALIFICATION_RECEIPT_MODE", "launched")
    if receipt_mode not in {"launched", "playing"}:
        raise SystemExit("OZMA_MEDIA_QUALIFICATION_RECEIPT_MODE must be launched or playing")
    catalog_server = QualificationCatalogServer(kodi, receipt_mode)
    report["qualification"] += f" with Kodi {receipt_mode} receipt"
    report["receipt_mode"] = receipt_mode

    radarr_response = requests.get(
        seerr_origin + "/api/v1/settings/radarr", headers=seerr_headers, timeout=20,
    )
    radarr_response.raise_for_status()
    instance_id = int(os.environ["OZMA_SEERR_REQUEST_SERVER_ID"])
    original_radarr = next(
        (row for row in radarr_response.json() if str(row.get("id")) == str(instance_id)), None,
    )
    if original_radarr is None or original_radarr.get("preventSearch") is not False:
        raise RuntimeError("Radarr search state changed from the expected false preflight")
    report["radarr_prevent_search"]["original"] = False
    radarr_origin = (
        f"{'https' if original_radarr.get('useSsl') else 'http'}://"
        f"{original_radarr['hostname']}:{original_radarr.get('port') or (443 if original_radarr.get('useSsl') else 80)}"
        f"{original_radarr.get('baseUrl', '').rstrip('/')}"
    )
    radarr_headers = {"X-Api-Key": original_radarr["apiKey"]}
    radarr_movies_response = requests.get(
        radarr_origin + "/api/v3/movie", headers=radarr_headers, timeout=20,
    )
    radarr_movies_response.raise_for_status()
    if any(row.get("tmdbId") == TMDB_ID for row in radarr_movies_response.json()):
        raise RuntimeError("Radarr already has Big Buck Bunny; refusing duplicate record cleanup")
    report["radarr_record_preflight_absent"] = True

    work = Path(tempfile.mkdtemp(prefix="ozma-live-seerr-launch-"))
    work.chmod(0o700)
    pending_path = work / "pending.db"
    index_path = work / "media.sqlite3"
    previous_index = os.environ.get("OZMA_MEDIA_INDEX_PATH")
    previous_user = os.environ.get("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID")
    os.environ["OZMA_MEDIA_INDEX_PATH"] = str(index_path)
    os.environ["OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID"] = os.environ["OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID"]
    config = VoiceConfig(
        nemo_origin="http://127.0.0.1:9",
        jellyfin=JellyfinConfig(
            origin=jellyfin, display_socket=work / "unused-display.sock", user_id=jellyfin_user_id,
        ),
        seerr=SeerrConfig(
            origin=seerr_origin,
            user_id=seerr_user_id,
            poll_seconds=1,
            watch_seconds=600,
            autoplay_seconds=1800,
            autoplay_requested_movies=True,
            watch_external_requests=True,
        ),
        pending_movies=pending_path,
        catalogs=[Catalog(
            provider="jellyfin", endpoint=catalog_server.endpoint,
            destinations=["virtual-display"],
        )],
        catalog_receivers={"virtual-display": Receiver(
            codecs={"h264"}, max_width=1920, max_height=1080,
        )},
    )
    pending = pending_for(config)
    assert pending is not None
    old_cursor = await seerr_client.newest_request_id()
    await pending.cursor(old_cursor)

    report["seerr_request_id"] = None
    request_id = None
    item_id = None
    request_media_id = None
    media_dir = None
    media_path = None
    watcher: asyncio.Task | None = None
    file_server: OneFileServer | None = None
    request_created = False
    radarr_restore_needed = False
    cleanup_errors: list[str] = []
    try:
        radarr_restore_needed = True
        report["radarr_prevent_search"]["enabled_http_status"] = set_radarr_prevent_search(
            seerr_origin, seerr_headers, instance_id, original_radarr, True,
        ) and 200
        reply = await seerr_client.request(movie)
        if not seerr_client.last_request_id or not seerr_client.last_request_id.isdigit():
            raise RuntimeError("Seerr accepted no recoverable numeric request identity")
        request_id = int(seerr_client.last_request_id)
        request_created = True
        report["seerr_request_id"] = request_id
        report["seerr_request_reply"] = reply
        request_body, _ = request_json(
            "GET", f"{seerr_origin}/api/v1/request/{request_id}", seerr_headers,
        )
        if (request_body.get("requestedBy") or {}).get("id") != seerr_user_id:
            raise RuntimeError("Seerr request was not attributed to the linked qualification user")
        report["seerr_request_status"] = request_body.get("status")
        request_media_id = (request_body.get("media") or {}).get("id")
        if request_body.get("status") not in {1, 2}:
            raise RuntimeError("New Seerr request is not in a watchable pending/approved state")
        report["radarr_prevent_search"]["request_submitted_with_search_disabled"] = True
        report["radarr_prevent_search"]["restore_http_status"] = set_radarr_prevent_search(
            seerr_origin, seerr_headers, instance_id, original_radarr, False,
        ) and 200
        radarr_restore_needed = False

        class Interaction:
            notifications: list[str] = []

            async def notify(self, text: str) -> None:
                self.notifications.append(text)

            async def confirm(self, _prompt: str) -> bool:
                return False

        interaction = Interaction()
        expected_occurrence = f"seerr-request:{request_id}"
        watch_deadline = time.monotonic() + 30
        watcher = asyncio.create_task(
            resume_movie_watches(config, viewer_token, interaction),
        )
        observed_watch = None
        while time.monotonic() < watch_deadline:
            for candidate in await pending.watching(recover=True):
                if candidate.occurrence == expected_occurrence:
                    observed_watch = candidate
                    break
            if observed_watch:
                break
            if watcher.done():
                await watcher
            await asyncio.sleep(0.1)
        if observed_watch is None:
            raise RuntimeError("Live Seerr request feed did not create its durable watch")
        report["watch_ingested_from_live_seerr_feed"] = True
        report["acquisition_after_request"] = [
            row.state.value for row in configured_runtime()[0].list_acquisitions(
                f"user:{os.environ['OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID']}",
                work_id=f"movie:tmdb:{TMDB_ID}",
            )
        ]

        folder_name = f"Ozma Seerr Launch Only {datetime.now().astimezone():%Y%m%d%H%M%S}"
        media_dir = LIBRARY_ROOT / folder_name
        media_path = media_dir / MEDIA_NAME
        stage_report = await asyncio.to_thread(stage_blender_sample, media_path)
        report["sample"] = stage_report

        # Keep Jellyfin's provider identity explicit even if metadata refresh is delayed.
        admin_auth = admin_headers["Authorization"]
        refresh_status = refresh_library(jellyfin, admin_auth)
        report["jellyfin_refresh_status"] = refresh_status
        item_deadline = time.monotonic() + 120
        matching = []
        while time.monotonic() < item_deadline:
            response = requests.get(
                jellyfin + f"/Users/{jellyfin_user_id}/Items",
                headers=viewer_auth,
                params={"Recursive": "true", "SearchTerm": TITLE,
                        "IncludeItemTypes": "Movie", "Limit": 20,
                        "Fields": "ProviderIds"},
                timeout=20,
            )
            response.raise_for_status()
            matching = [
                item for item in response.json().get("Items", [])
                if str((item.get("ProviderIds") or {}).get("Tmdb")) == str(TMDB_ID)
            ]
            if len(matching) == 1:
                break
            time.sleep(1)
        if len(matching) != 1:
            raise RuntimeError("Jellyfin did not expose exactly one viewer-scoped TMDB-matched sample")
        item_id = matching[0]["Id"]
        report["jellyfin_item_id"] = item_id
        report["jellyfin_viewer_item_count"] = 1

        kodi_host = urlsplit(os.environ["OZMA_KODI_URL"]).hostname
        if not kodi_host:
            raise RuntimeError("Kodi URL has no receiver hostname")
        file_server = OneFileServer(media_path, kodi_host)
        file_server.start()
        catalog_server.source_url = file_server.url
        catalog_server.start()
        launch_deadline = time.monotonic() + 60
        watch_state = None
        while time.monotonic() < launch_deadline:
            watch_state = await pending.state(observed_watch)
            if watch_state and watch_state[0] == "done":
                break
            if watcher.done():
                await watcher
                break
            await asyncio.sleep(0.2)
        if not watch_state or watch_state[0] != "done" or catalog_server.play_calls != 1:
            raise RuntimeError("Live Seerr watch did not complete exactly one configured catalogue playback")
        report["watch_result"] = watch_state[1]
        report["catalogue_search_calls"] = catalog_server.search_calls
        report["catalogue_play_calls"] = catalog_server.play_calls
        report["receiver_receipt"] = receipt_mode
        report["playback_verified_by_watcher"] = catalog_server.playback_verified
        if receipt_mode == "playing":
            report["receiver_advancing_position_seconds"] = catalog_server.playback_position_seconds
        report["interaction_notifications"] = interaction.notifications

        index_binding = configured_runtime()
        if index_binding is None:
            raise RuntimeError("Temporary acquisition index binding was not configured")
        index, principal_scope = index_binding
        acquisitions = index.list_acquisitions(
            principal_scope, work_id=f"movie:tmdb:{TMDB_ID}",
        )
        matching_acquisitions = [row for row in acquisitions if row.acquisition_id == expected_occurrence]
        if len(matching_acquisitions) != 1:
            raise RuntimeError("The watch did not retain exactly one acquisition record")
        acquisition = matching_acquisitions[0]
        report["acquisition_after_receipt"] = acquisition.state.value
        report["acquisition_request_id_matches"] = acquisition.provider_request_id == str(request_id)
        expected_state = (
            AcquisitionState.playable if receipt_mode == "playing"
            else AcquisitionState.imported
        )
        if acquisition.state is not expected_state:
            raise RuntimeError(
                f"A {receipt_mode} receipt produced {acquisition.state.value}; expected {expected_state.value}"
            )
        if acquisition.provider_request_id != str(request_id):
            raise RuntimeError("The acquisition was not correlated to the live Seerr request")

        receiver_deadline = time.monotonic() + 10
        receiver_item = None
        while time.monotonic() < receiver_deadline:
            players = await kodi._kodi("Player.GetActivePlayers")
            if players:
                if len(players) != 1 or players[0].get("type") != "video":
                    raise RuntimeError("Kodi started an unexpected player; refusing broad cleanup")
                receiver_item = await kodi._kodi(
                    "Player.GetItem", {"playerid": players[0]["playerid"]},
                )
                if (receiver_item.get("item") or {}).get("label") == MEDIA_NAME:
                    await kodi._kodi("Player.Stop", {"playerid": players[0]["playerid"]})
                    break
                raise RuntimeError("Kodi started a different item; refusing to stop it")
            await asyncio.sleep(0.2)
        if not receiver_item:
            raise RuntimeError("Kodi did not read back the qualification item for cleanup")
        idle_deadline = time.monotonic() + 5
        while time.monotonic() < idle_deadline:
            if not await kodi._kodi("Player.GetActivePlayers"):
                break
            await asyncio.sleep(0.2)
        if await kodi._kodi("Player.GetActivePlayers"):
            raise RuntimeError("Kodi remained active after qualification playback stop")
        report["receiver_item_label"] = (receiver_item.get("item") or {}).get("label")
        report["receiver_idle_after_stop"] = True
        with file_server.lock:
            report["receiver_http_requests"] = file_server.request_count
            report["receiver_http_bytes"] = file_server.bytes_sent
            report["receiver_http_statuses"] = list(file_server.statuses)
        if file_server.request_count < 1 or file_server.bytes_sent < 1:
            raise RuntimeError("Kodi did not read the one-file qualification endpoint")
        return report
    finally:
        if watcher is not None and not watcher.done():
            watcher.cancel()
            try:
                await watcher
            except asyncio.CancelledError:
                pass
        if file_server is not None:
            active = await kodi._kodi("Player.GetActivePlayers")
            for player in active:
                item = await kodi._kodi("Player.GetItem", {"playerid": player["playerid"]})
                if (item.get("item") or {}).get("label") == MEDIA_NAME:
                    await kodi._kodi("Player.Stop", {"playerid": player["playerid"]})
            deadline = time.monotonic() + 5
            while await kodi._kodi("Player.GetActivePlayers") and time.monotonic() < deadline:
                await asyncio.sleep(0.2)
            file_server.close()
        catalog_server.close()
        if item_id is None and media_path is not None:
            try:
                exact_path_query = requests.get(
                    jellyfin + "/Items", headers=admin_headers,
                    params={"Recursive": "true", "IncludeItemTypes": "Movie", "Limit": 100,
                            "Fields": "Path,ProviderIds"}, timeout=20,
                )
                exact_path_query.raise_for_status()
                matches = [
                    row for row in exact_path_query.json().get("Items", [])
                    if row.get("Path") == str(media_path)
                ]
                if len(matches) == 1:
                    item_id = matches[0]["Id"]
            except Exception as exc:
                cleanup_errors.append("jellyfin_item_recovery:" + type(exc).__name__)
        if item_id is not None:
            status_code = remove_exact_item(jellyfin, admin_headers["Authorization"], item_id)
            report.setdefault("cleanup", {})["jellyfin_item_delete_status"] = status_code
        if media_dir is not None and media_dir.exists():
            shutil.rmtree(media_dir)
        try:
            report.setdefault("cleanup", {})["jellyfin_refresh_status"] = refresh_library(
                jellyfin, admin_headers["Authorization"],
            )
            if media_dir:
                report["cleanup"]["viewer_matches_after"] = len(
                    [item for item in viewer_items(jellyfin, viewer_token, jellyfin_user_id, TITLE)
                     if item.get("Name") == TITLE]
                )
            report["cleanup"]["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        except Exception as exc:
            cleanup_errors.append(type(exc).__name__)

        if request_created and request_id is not None:
            try:
                _, status_code = request_json(
                    "DELETE", f"{seerr_origin}/api/v1/request/{request_id}", seerr_headers,
                )
                report.setdefault("cleanup", {})["seerr_request_delete_status"] = status_code
            except Exception as exc:
                cleanup_errors.append("seerr_request_delete:" + type(exc).__name__)
        if request_media_id is not None:
            try:
                latest = requests.get(
                    seerr_origin + "/api/v1/request",
                    headers=seerr_headers,
                    params={"take": 100, "skip": 0, "filter": "all", "sort": "added"},
                    timeout=20,
                )
                latest.raise_for_status()
                still_referenced = any(
                    (entry.get("media") or {}).get("id") == request_media_id
                    for entry in latest.json().get("results", [])
                )
                report.setdefault("cleanup", {})["seerr_media_still_referenced"] = still_referenced
                if not still_referenced:
                    response = requests.delete(
                        f"{seerr_origin}/api/v1/media/{request_media_id}",
                        headers=seerr_headers, timeout=20,
                    )
                    report["cleanup"]["seerr_media_delete_status"] = response.status_code
                    if response.status_code not in {200, 204, 404}:
                        response.raise_for_status()
            except Exception as exc:
                cleanup_errors.append("seerr_media_cleanup:" + type(exc).__name__)

        if radarr_restore_needed:
            try:
                report.setdefault("cleanup", {})["radarr_restore_http_status"] = set_radarr_prevent_search(
                    seerr_origin, seerr_headers, instance_id, original_radarr, False,
                ) and 200
                radarr_restore_needed = False
            except Exception as exc:
                cleanup_errors.append("radarr_restore:" + type(exc).__name__)
        try:
            final_radarr, _ = request_json(
                "GET", seerr_origin + "/api/v1/settings/radarr", seerr_headers,
            )
            final_instance = next(row for row in final_radarr if str(row.get("id")) == str(instance_id))
            report.setdefault("cleanup", {})["radarr_prevent_search_restored"] = (
                final_instance.get("preventSearch") is False
            )
        except Exception as exc:
            cleanup_errors.append("radarr_readback:" + type(exc).__name__)

        if request_created:
            try:
                radarr_movies_response = requests.get(
                    radarr_origin + "/api/v3/movie", headers=radarr_headers, timeout=20,
                )
                radarr_movies_response.raise_for_status()
                records = [
                    row for row in radarr_movies_response.json()
                    if row.get("tmdbId") == TMDB_ID
                ]
                if records:
                    if len(records) != 1:
                        raise RuntimeError("Radarr has multiple Big Buck Bunny records")
                    record = records[0]
                    if record.get("hasFile") is not False or not str(record.get("path", "")).startswith(
                        "/media/ozma-qualification/"
                    ):
                        raise RuntimeError("Radarr record is not a file-free qualification-root record")
                    queue_response = requests.get(
                        radarr_origin + "/api/v3/queue",
                        headers=radarr_headers,
                        params={"page": 1, "pageSize": 100, "includeUnknownMovieItems": "true"},
                        timeout=20,
                    )
                    queue_response.raise_for_status()
                    if any(
                        (row.get("movie") or {}).get("tmdbId") == TMDB_ID
                        for row in queue_response.json().get("records", [])
                    ):
                        raise RuntimeError("Radarr has a Big Buck Bunny queue item; refusing deletion")
                    deletion = requests.delete(
                        radarr_origin + f"/api/v3/movie/{record['id']}",
                        headers=radarr_headers,
                        params={"deleteFiles": "false"},
                        timeout=20,
                    )
                    report.setdefault("cleanup", {})["radarr_record_delete_status"] = deletion.status_code
                    deletion.raise_for_status()
                    readback = requests.get(
                        radarr_origin + f"/api/v3/movie/{record['id']}",
                        headers=radarr_headers, timeout=20,
                    )
                    report["cleanup"]["radarr_record_absent"] = readback.status_code == 404
                    if readback.status_code != 404:
                        raise RuntimeError("Radarr qualification movie remained after deletion")
                else:
                    report.setdefault("cleanup", {})["radarr_record_absent"] = True
                queue_response = requests.get(
                    radarr_origin + "/api/v3/queue",
                    headers=radarr_headers,
                    params={"page": 1, "pageSize": 100, "includeUnknownMovieItems": "true"},
                    timeout=20,
                )
                queue_response.raise_for_status()
                report["cleanup"]["radarr_queue_matches_after"] = sum(
                    (row.get("movie") or {}).get("tmdbId") == TMDB_ID
                    for row in queue_response.json().get("records", [])
                )
            except Exception as exc:
                cleanup_errors.append("radarr_movie_cleanup:" + type(exc).__name__)

        report.setdefault("cleanup", {})["errors"] = cleanup_errors
        report["cleanup"]["receiver_active_players"] = len(await kodi._kodi("Player.GetActivePlayers"))
        report["cleanup"]["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        if request_created and request_id is not None:
            response = requests.get(
                f"{seerr_origin}/api/v1/request/{request_id}",
                headers=seerr_headers, timeout=20,
            )
            report["cleanup"]["seerr_request_absent"] = response.status_code == 404
            metadata_response = requests.get(
                f"{seerr_origin}/api/v1/movie/{TMDB_ID}",
                headers=seerr_headers, timeout=20,
            )
            metadata_response.raise_for_status()
            media_info_after = metadata_response.json().get("mediaInfo") or {}
            report["cleanup"]["seerr_media_absent"] = not media_info_after.get("id")
        report["cleanup"]["clean"] = (
            not cleanup_errors
            and report["cleanup"].get("receiver_active_players") == 0
            and report["cleanup"].get("qualification_root_empty") is True
            and report["cleanup"].get("radarr_prevent_search_restored") is True
            and report["cleanup"].get("seerr_request_absent") is True
            and report["cleanup"].get("seerr_media_absent") is True
            and report["cleanup"].get("radarr_record_absent") is True
            and report["cleanup"].get("radarr_queue_matches_after") == 0
        )
        EVIDENCE.mkdir(parents=True, exist_ok=True, mode=0o700)
        evidence = EVIDENCE / f"live-seerr-{receipt_mode}-continuation-2026-12-15.json"
        evidence.write_text(json.dumps(report, indent=2) + "\n")
        evidence.chmod(0o600)
        shutil.rmtree(work, ignore_errors=True)
        if previous_index is None:
            os.environ.pop("OZMA_MEDIA_INDEX_PATH", None)
        else:
            os.environ["OZMA_MEDIA_INDEX_PATH"] = previous_index
        if previous_user is None:
            os.environ.pop("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", None)
        else:
            os.environ["OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID"] = previous_user
        report["protected_evidence"] = str(evidence)


def main() -> None:
    report = asyncio.run(main_async())
    print(json.dumps(report, indent=2))
    mode = os.environ.get("OZMA_MEDIA_QUALIFICATION_RECEIPT_MODE", "launched")
    print("protected_evidence=" + str(EVIDENCE / f"live-seerr-{mode}-continuation-2026-12-15.json"))
    if not report.get("cleanup", {}).get("clean"):
        raise SystemExit("Live Seerr continuation cleanup did not verify clean")


if __name__ == "__main__":
    main()
