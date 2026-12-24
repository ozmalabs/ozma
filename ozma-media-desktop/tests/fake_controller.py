# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Loopback-only fake media controller for exercising the real native CLI.

Implements the subset of ``/api/v1/media`` endpoints used by
``ozma-media-native`` for direct playback: authenticated catalog
browse/search, exact-edition offer select, track probing, direct content with
Range, progress read/write, and the exclusive playback lease (open/event). No HLS and no live
providers; callers must supply a locally generated synthetic clip.
"""
from __future__ import annotations

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import secrets
import threading
import time
from urllib.parse import parse_qs, unquote, urlsplit

WORK_ID = "movie:tmdb:123"
EDITION_PRIMARY = "ozma-local:clip1"
EDITION_EXTENDED = "ozma-local:extended"
OFFER_PRIMARY = "offer:clip1"
OFFER_EXTENDED = "offer:extended"

CATALOG = [
    {
        "provider": "ozma-local",
        "provider_item_id": "clip1",
        "principal_scope": "viewer:test",
        "title": "Synthetic Clip",
        "media_type": "movie",
        "release_year": 2026,
        "source_revision": "r1",
        "freshness": "fresh",
        "media_identity": {
            "work_id": WORK_ID,
            "edition_id": EDITION_PRIMARY,
            "identity_namespace": "ozma-asset",
            "identity_value": "clip1",
        },
    },
    {
        "provider": "ozma-local",
        "provider_item_id": "clip2",
        "principal_scope": "viewer:test",
        "title": "Synthetic Clip Extended",
        "media_type": "movie",
        "release_year": 2027,
        "source_revision": "r1",
        "freshness": "fresh",
        "media_identity": {
            "work_id": WORK_ID,
            "edition_id": EDITION_EXTENDED,
            "identity_namespace": "ozma-asset",
            "identity_value": "clip2",
        },
    },
    {
        "provider": "ozma-local",
        "provider_item_id": "clip3",
        "principal_scope": "viewer:test",
        "title": "Second Feature",
        "media_type": "movie",
        "release_year": 2020,
        "source_revision": "r1",
        "freshness": "fresh",
        "media_identity": {
            "work_id": "movie:tmdb:456",
            "edition_id": "ozma-local:clip3",
            "identity_namespace": "ozma-asset",
            "identity_value": "clip3",
        },
    },
]

OFFERS = {
    EDITION_PRIMARY: {
        "offer_id": OFFER_PRIMARY,
        "work_id": WORK_ID,
        "edition_id": EDITION_PRIMARY,
        "rendition_id": "h264-180p",
        "provider": "ozma-local",
        "provider_item_id": "clip1",
        "principal_scope": "viewer:test",
        "source_revision": "r1",
        "readiness": "ready",
        "width": 320,
        "height": 180,
        "video_codec": "h264",
    },
    EDITION_EXTENDED: {
        "offer_id": OFFER_EXTENDED,
        "work_id": WORK_ID,
        "edition_id": EDITION_EXTENDED,
        "rendition_id": "h264-180p",
        "provider": "ozma-local",
        "provider_item_id": "clip2",
        "principal_scope": "viewer:test",
        "source_revision": "r1",
        "readiness": "ready",
        "width": 320,
        "height": 180,
        "video_codec": "h264",
    },
}
OFFERS_BY_ID = {offer["offer_id"]: offer for offer in OFFERS.values()}


class FakeController:
    def __init__(self, token: str, clip_bytes: bytes, duration_ms: int = 5000):
        self.token = token
        self.clip_bytes = clip_bytes
        self.duration_ms = duration_ms
        self.lock = threading.Lock()
        self.leases: dict[str, dict] = {}
        self.owner_generations: dict[str, int] = {}
        self.progress: dict[tuple[str, str], tuple[int, int]] = {}
        self.requests: list[dict] = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), self._make_handler())
        self.server.daemon_threads = True
        self.server.fake = self  # type: ignore[attr-defined]
        self.thread = threading.Thread(target=self.server.serve_forever, name="fake-media-controller", daemon=True)

    @property
    def base_url(self) -> str:
        host, port = self.server.server_address[:2]
        return f"http://{host}:{port}"

    def start(self) -> "FakeController":
        self.thread.start()
        return self

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=3.0)

    def active_lease(self) -> dict | None:
        with self.lock:
            for lease in self.leases.values():
                if lease["active"]:
                    return dict(lease)
        return None

    def lease_events(self) -> list[tuple[str, int]]:
        with self.lock:
            result = []
            for lease in self.leases.values():
                result.extend(lease["events"])
            return result

    def _make_handler(self):
        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, _format, *_args):  # silence test output
                pass

            def _send_json(self, status: int, payload) -> None:
                body = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def _read_json(self):
                length = int(self.headers.get("Content-Length", "0") or 0)
                raw = self.rfile.read(length) if length else b""
                if not raw:
                    return {}
                return json.loads(raw.decode("utf-8"))

            def _authorized(self, fake: FakeController) -> bool:
                header = self.headers.get("Authorization")
                if header != f"Bearer {fake.token}":
                    self._send_json(401, {"detail": "Authentication required"})
                    return False
                return True

            def _serve_content(self, fake: FakeController) -> None:
                data = fake.clip_bytes
                total = len(data)
                range_header = self.headers.get("Range")
                if_range = self.headers.get("If-Range")
                etag = '"clip-etag"'
                status = 200
                body = data
                content_range = None
                if range_header and (if_range is None or if_range == etag):
                    spec = range_header.strip()
                    if spec.startswith("bytes=") and "," not in spec:
                        start_s, end_s = spec[len("bytes="):].split("-", 1)
                        parsed = None
                        try:
                            if start_s == "" and end_s != "":
                                suffix = int(end_s)
                                if suffix > 0:
                                    parsed = (max(0, total - suffix), total - 1)
                            elif end_s == "":
                                start = int(start_s)
                                if 0 <= start < total:
                                    parsed = (start, total - 1)
                            else:
                                start, end = int(start_s), int(end_s)
                                if 0 <= start <= end:
                                    parsed = (start, min(end, total - 1))
                        except ValueError:
                            parsed = None
                        if parsed is None:
                            self.send_response(416)
                            self.send_header("Content-Range", f"bytes */{total}")
                            self.send_header("Content-Length", "0")
                            self.end_headers()
                            return
                        status = 206
                        start, end = parsed
                        body = data[start:end + 1]
                        content_range = f"bytes {start}-{end}/{total}"
                self.send_response(status)
                self.send_header("Content-Type", "video/mp4")
                self.send_header("Accept-Ranges", "bytes")
                self.send_header("Cache-Control", "private, no-store")
                self.send_header("ETag", etag)
                if content_range:
                    self.send_header("Content-Range", content_range)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                if self.command != "HEAD":
                    try:
                        self.wfile.write(body)
                    except (BrokenPipeError, ConnectionResetError):
                        pass

            def _handle(self, method: str) -> None:
                fake: FakeController = self.server.fake  # type: ignore[attr-defined]
                split = urlsplit(self.path)
                path = unquote(split.path)
                query = {k: v[-1] for k, v in parse_qs(split.query).items()}
                with fake.lock:
                    fake.requests.append(
                        {"method": method, "path": path, "authorization": self.headers.get("Authorization")}
                    )
                if not self._authorized(fake):
                    return
                if method == "GET" and path == "/api/v1/media/catalog/search":
                    q = query.get("q", "")
                    if not q or len(q) > 200:
                        self._send_json(422, {"detail": "q must contain 1 to 200 characters"})
                        return
                    mode = query.get("mode", "substring")
                    needle = q.lower()
                    items = []
                    for item in CATALOG:
                        title = item["title"].lower()
                        if title.startswith(needle) if mode == "prefix" else needle in title:
                            items.append(item)
                    self._send_json(200, {"items": items, "next_cursor": None, "snapshot_revision": 1, "principal_scope": "viewer:test"})
                    return
                if method == "GET" and path == "/api/v1/media/catalog/browse":
                    items = list(CATALOG)
                    if "provider" in query:
                        items = [i for i in items if i["provider"] == query["provider"]]
                    if "media_type" in query:
                        items = [i for i in items if i["media_type"] == query["media_type"]]
                    self._send_json(200, {"items": items, "next_cursor": None, "snapshot_revision": 1, "principal_scope": "viewer:test"})
                    return
                if method == "GET" and path == "/api/v1/media/offers/select":
                    work_id = query.get("work_id", "")
                    edition = query.get("edition_id")
                    offer = None
                    for candidate in OFFERS.values():
                        if candidate["work_id"] == work_id and (edition is None or candidate["edition_id"] == edition):
                            offer = candidate
                            break
                    if offer is None:
                        self._send_json(404, {"detail": "No ready authorized media offer matches this request"})
                        return
                    content_url = f"/api/v1/media/offers/{offer['offer_id'].replace(':', '%3A')}/content"
                    self._send_json(200, {"offer": offer, "content_url": content_url, "readiness": "ready", "expected_wait_ms": 0})
                    return
                if method == "GET" and path.startswith("/api/v1/media/offers/") and path.endswith("/tracks"):
                    offer_id = path[len("/api/v1/media/offers/"):-len("/tracks")]
                    offer = OFFERS_BY_ID.get(offer_id)
                    if offer is None:
                        self._send_json(404, {"detail": "Ready media offer is unavailable"})
                        return
                    self._send_json(200, {
                        "offer_id": offer_id,
                        "source_revision": offer["source_revision"],
                        "container": "mov,mp4,m4a,3gp,3g2,mj2",
                        "video_codec": offer["video_codec"],
                        "audio_tracks": [{
                            "stream_index": 1,
                            "codec": "aac",
                            "language": None,
                            "channels": 1,
                            "channel_layout": "mono",
                            "default": True,
                        }],
                        "subtitle_tracks": [],
                    })
                    return
                if method == "GET" and path == "/api/v1/media/progress":
                    key = (query.get("work_id", ""), query.get("edition_id", ""))
                    with fake.lock:
                        record = fake.progress.get(key)
                    progress = None
                    if record:
                        progress = {
                            "principal_scope": "viewer:test",
                            "work_id": key[0],
                            "edition_id": key[1],
                            "position_ms": record[0],
                            "duration_ms": record[1],
                            "watched": False,
                            "updated_at": "2026-12-24T00:00:00+00:00",
                        }
                    self._send_json(200, {"progress": progress, "provider_progress": None})
                    return
                if method == "POST" and path == "/api/v1/media/progress":
                    body = self._read_json()
                    position_ms = int(body.get("position_ms", 0))
                    duration_ms = int(body.get("duration_ms", 0))
                    offer = OFFERS_BY_ID.get(body.get("offer_id", ""))
                    key = (offer["work_id"], offer["edition_id"]) if offer else (WORK_ID, EDITION_PRIMARY)
                    with fake.lock:
                        fake.progress[key] = (position_ms, duration_ms)
                    self._send_json(200, {"progress": {
                        "principal_scope": "viewer:test",
                        "work_id": key[0],
                        "edition_id": key[1],
                        "position_ms": position_ms,
                        "duration_ms": duration_ms,
                        "watched": False,
                        "updated_at": "2026-12-24T00:00:00+00:00",
                    }})
                    return
                if method == "GET" and path.startswith("/api/v1/media/offers/") and path.endswith("/content"):
                    offer_id = path[len("/api/v1/media/offers/"):-len("/content")]
                    if offer_id not in OFFERS_BY_ID:
                        self._send_json(404, {"detail": "Ready media offer is unavailable"})
                        return
                    self._serve_content(fake)
                    return
                if method == "HEAD" and path.startswith("/api/v1/media/offers/") and path.endswith("/content"):
                    self._serve_content(fake)
                    return
                if method == "POST" and path == "/api/v1/media/playback/open":
                    body = self._read_json()
                    offer = OFFERS_BY_ID.get(body.get("offer_id", ""))
                    if offer is None:
                        self._send_json(404, {"detail": {"code": "offer_unavailable", "message": "Ready media offer is unavailable"}})
                        return
                    encoder_id = body.get("encoder_id", "")
                    if encoder_id != "direct":
                        self._send_json(404, {"detail": {"code": "encoder_unavailable", "message": "encoder unavailable"}})
                        return
                    owner_id = str(body.get("owner_id", ""))
                    with fake.lock:
                        if any(l["active"] and l["owner_id"] == owner_id for l in fake.leases.values()):
                            self._send_json(409, {"detail": {"code": "playback_lease_conflict", "message": "An active playback lease already exists for this owner"}})
                            return
                        generation = fake.owner_generations.get(owner_id, 0) + 1
                        fake.owner_generations[owner_id] = generation
                        session_id = secrets.token_hex(16)
                        lease_token = secrets.token_hex(24)
                        fake.leases[session_id] = {
                            "session_id": session_id,
                            "offer_id": offer["offer_id"],
                            "owner_id": owner_id,
                            "encoder_id": encoder_id,
                            "destination_id": body.get("destination_id", ""),
                            "generation": generation,
                            "lease_token": lease_token,
                            "last_sequence": 0,
                            "state": "opening",
                            "active": True,
                            "events": [],
                            "opened_at": time.monotonic(),
                        }
                    self._send_json(200, {"session_id": session_id, "generation": generation, "lease_token": lease_token})
                    return
                if method == "POST" and path == "/api/v1/media/playback/event":
                    body = self._read_json()
                    session_id = body.get("session_id", "")
                    event = body.get("event", "")
                    with fake.lock:
                        lease = fake.leases.get(session_id)
                        if lease is None:
                            self._send_json(404, {"detail": {"code": "lease_unavailable", "message": "Playback lease is unavailable"}})
                            return
                        if lease["lease_token"] != body.get("lease_token") or lease["generation"] != body.get("generation"):
                            self._send_json(409, {"detail": {"code": "lease_stale", "message": "Playback lease token or generation is stale"}})
                            return
                        if not lease["active"]:
                            self._send_json(409, {"detail": {"code": "lease_lost", "message": "Playback session is no longer active"}})
                            return
                        sequence = body.get("sequence")
                        if not isinstance(sequence, int) or sequence == 0 or sequence <= lease["last_sequence"]:
                            self._send_json(409, {"detail": {"code": "lease_sequence_stale", "message": "Playback event sequence must be strictly increasing from 1"}})
                            return
                        lease["last_sequence"] = sequence
                        lease["events"].append((event, int(body.get("position_ms", 0))))
                        if event in ("playing", "paused", "ended", "failed", "closed", "lost"):
                            lease["state"] = event
                            if event in ("ended", "failed", "closed", "lost"):
                                lease["active"] = False
                        state = lease["state"]
                        generation = lease["generation"]
                    self._send_json(200, {"state": state, "generation": generation, "sequence": sequence})
                    return
                self._send_json(404, {"detail": f"fake controller does not implement {method} {path}"})

            def do_GET(self):
                self._handle("GET")

            def do_HEAD(self):
                self._handle("HEAD")

            def do_POST(self):
                self._handle("POST")

            def do_DELETE(self):
                self._handle("DELETE")

        return Handler
