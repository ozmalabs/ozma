#!/usr/bin/env python3
"""Loopback fixture extension for the W6 two-tenant read contract.

Serves the unmodified W6 ``index.html`` and component assets read-only while
extending the synthetic history/events contract with two profile-scoped
tenants, membership checks, overlapping labels, and mutation guard state
(read markers, presence and mutation log). Each tenant is bound to its own
server instance on a separate loopback origin.
"""

from __future__ import annotations

import copy
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from seed import WIRE_TENANT, seed

PARENT = Path(__file__).resolve().parents[2]
INDEX_PATH = PARENT / "index.html"
COMPONENTS = {
    "/components/message-list.js": "text/javascript; charset=utf-8",
    "/components/message-list.css": "text/css; charset=utf-8",
    "/components/channel-controls.css": "text/css; charset=utf-8",
}


class ContractFixtureServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, server_address, handler_class, tenant: str, version: str):
        super().__init__(server_address, handler_class)
        self.tenant_name = tenant
        self.version = version
        self.tenant_data = copy.deepcopy(seed(version)["tenants"][tenant])
        self.requests: list[str] = []
        self.request_log: list[dict] = []
        self._lock = threading.Lock()

    def record(self, method: str, target: str) -> None:
        with self._lock:
            self.requests.append(target)
            self.request_log.append({"method": method, "target": target})

    def contract_requests(self) -> list[str]:
        with self._lock:
            return [
                entry["target"]
                for entry in self.request_log
                if urlsplit(entry["target"]).path in ("/history", "/events")
            ]

    def guard_snapshot(self) -> dict:
        with self._lock:
            return {
                "read_markers": copy.deepcopy(self.tenant_data["read_markers"]),
                "presence": copy.deepcopy(self.tenant_data["presence"]),
                "mutation_log": copy.deepcopy(self.tenant_data["mutation_log"]),
            }


class ContractHandler(BaseHTTPRequestHandler):
    server_version = "OzmaW6ContractFixture/1.0"

    def log_message(self, format, *args):  # noqa: A002 - stdlib signature
        pass

    def _send(self, status: int, body: bytes | str, content_type: str) -> None:
        data = body.encode("utf-8") if isinstance(body, str) else body
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def _json(self, status: int, payload: dict) -> None:
        self._send(
            status,
            json.dumps(payload, ensure_ascii=False),
            "application/json; charset=utf-8",
        )

    def _history(self, query: dict) -> None:
        data = self.server.tenant_data
        channel = query.get("channel", ["a"])[0] or "a"
        if channel not in data["membership"]:
            self._json(400, {"error": "unknown channel"})
            return
        if not data["membership"][channel]:
            self._json(403, {"error": "not a member"})
            return
        cursor = query.get("cursor", [""])[0]
        channel_data = data["channels"][channel]
        page = channel_data["pages"].get(cursor)
        if page is None:
            self._json(400, {"error": "unknown cursor"})
            return
        self._json(
            200,
            {
                "tenant": WIRE_TENANT,
                "channel": channel,
                "seq": channel_data["seq"],
                "rows": copy.deepcopy(page["rows"]),
                "next": page["next"],
            },
        )

    def _events(self, query: dict) -> None:
        data = self.server.tenant_data
        channel = query.get("channel", ["a"])[0] or "a"
        if channel not in data["membership"]:
            self._json(400, {"error": "unknown channel"})
            return
        if not data["membership"][channel]:
            self._json(403, {"error": "not a member"})
            return
        after_raw = query.get("after", ["0"])[0] or "0"
        try:
            after = int(after_raw)
        except ValueError:
            self._json(400, {"error": "invalid after"})
            return
        if after < 0:
            after = 0
        channel_data = data["channels"][channel]
        self._json(
            200,
            {
                "tenant": WIRE_TENANT,
                "channel": channel,
                "events": [
                    copy.deepcopy(event)
                    for event in channel_data["events"]
                    if event["seq"] > after
                ],
            },
        )

    def _mutate(self, method: str) -> None:
        length_raw = self.headers.get("Content-Length", "0")
        try:
            length = max(0, int(length_raw))
        except ValueError:
            length = 0
        raw = self.rfile.read(length) if length else b""
        parts = urlsplit(self.path)
        route = parts.path
        with self.server._lock:
            data = self.server.tenant_data
            op = {"op": "mutation", "method": method, "route": route}
            data["mutation_log"].append(op)
            if route == "/read-marker":
                try:
                    payload = json.loads(raw or b"{}")
                except ValueError:
                    payload = {}
                if isinstance(payload, dict):
                    data["read_markers"].append(
                        {
                            "channel": payload.get("channel", "a"),
                            "reader": payload.get("reader", "unknown"),
                            "last_read_id": payload.get("last_read_id", 0),
                        }
                    )
            elif route == "/presence":
                try:
                    payload = json.loads(raw or b"{}")
                except ValueError:
                    payload = {}
                if isinstance(payload, dict):
                    data["presence"].append(
                        {
                            "channel": payload.get("channel", "a"),
                            "user": payload.get("user", "unknown"),
                            "status": payload.get("status", "unknown"),
                        }
                    )
        if route in ("/read-marker", "/presence", "/messages"):
            self._json(200, {"ok": True})
        else:
            self._json(404, {"error": "not found"})

    def do_GET(self):  # noqa: N802 - stdlib signature
        self.server.record("GET", self.path)
        parts = urlsplit(self.path)
        route = parts.path
        query = parse_qs(parts.query, keep_blank_values=True)

        if route in COMPONENTS:
            asset = PARENT / route[1:]
            self._send(200, asset.read_bytes(), COMPONENTS[route])
            return
        if route in ("/", "/index.html"):
            self._send(
                200,
                INDEX_PATH.read_bytes(),
                "text/html; charset=utf-8",
            )
            return
        if route == "/history":
            self._history(query)
            return
        if route == "/events":
            self._events(query)
            return
        if route == "/favicon.ico":
            self._send(204, b"", "image/x-icon")
            return
        self._json(404, {"error": "not found"})

    def do_POST(self):  # noqa: N802 - stdlib signature
        self.server.record("POST", self.path)
        self._mutate("POST")

    def do_PUT(self):  # noqa: N802 - stdlib signature
        self.server.record("PUT", self.path)
        self._mutate("PUT")

    def do_PATCH(self):  # noqa: N802 - stdlib signature
        self.server.record("PATCH", self.path)
        self._mutate("PATCH")

    def do_DELETE(self):  # noqa: N802 - stdlib signature
        self.server.record("DELETE", self.path)
        self._mutate("DELETE")


def make_server(tenant: str, version: str = "v1", port: int = 0) -> ContractFixtureServer:
    if tenant not in ("north", "south"):
        raise ValueError(f"unknown tenant: {tenant}")
    return ContractFixtureServer(
        ("127.0.0.1", int(port)),
        ContractHandler,
        tenant=tenant,
        version=version,
    )
