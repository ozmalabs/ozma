#!/usr/bin/env python3
"""Synthetic W6 web fixture for the tiered-intent channel workflow.

Serves a small read-only channel UI plus the fixed history/events contract on
127.0.0.1. Every GET target is recorded on ``server.requests`` for independent
checks. Standard library only.

Usage:
    python3 fixture.py --port 8765
"""

from __future__ import annotations

import argparse
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

TENANT = "demo"
CHANNELS = ("a", "b")
AUTHOR = "Ada"
INDEX_PATH = Path(__file__).with_name("index.html")
COMPONENTS = {
    '/components/message-list.js': 'text/javascript; charset=utf-8',
    '/components/message-list.css': 'text/css; charset=utf-8',
    '/components/channel-controls.css': 'text/css; charset=utf-8',
}


def _row(row_id: int, revision: int, text: str) -> dict:
    return {
        "id": row_id,
        "revision": revision,
        "author": AUTHOR,
        "text": text,
    }


def _history_payload(channel: str, cursor: str) -> dict | None:
    if cursor == "":
        rows = [
            _row(3, 1, f"{channel}-3"),
            _row(4, 1, f"{channel}-4"),
        ]
        next_cursor = "older"
    elif cursor == "older":
        rows = [
            _row(1, 1, f"{channel}-1"),
            _row(2, 1, f"{channel}-2"),
        ]
        next_cursor = None
    else:
        return None
    return {
        "tenant": TENANT,
        "channel": channel,
        "seq": 0,
        "rows": rows,
        "next": next_cursor,
    }


def _events_payload(channel: str, after: int) -> dict:
    events = [
        {
            "seq": 1,
            "kind": "edit",
            "row": _row(3, 2, f"{channel}-3-edited"),
        },
        {
            "seq": 2,
            "kind": "delete",
            "id": 4,
        },
        {
            "seq": 3,
            "kind": "add",
            "row": _row(5, 1, f"{channel}-5"),
        },
    ]
    return {
        "tenant": TENANT,
        "channel": channel,
        "events": [event for event in events if event["seq"] > after],
    }


class FixtureServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, server_address, handler_class):
        super().__init__(server_address, handler_class)
        self.requests: list[str] = []
        self._requests_lock = threading.Lock()

    def record(self, target: str) -> None:
        with self._requests_lock:
            self.requests.append(target)


class FixtureHandler(BaseHTTPRequestHandler):
    server_version = "OzmaW6Fixture/1.0"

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
            json.dumps(payload),
            "application/json; charset=utf-8",
        )

    def do_GET(self):  # noqa: N802 - stdlib signature
        self.server.record(self.path)
        parts = urlsplit(self.path)
        route = parts.path
        query = parse_qs(parts.query, keep_blank_values=True)

        if route in COMPONENTS:
            asset = INDEX_PATH.parent / route[1:]
            self._send(200, asset.read_bytes(), COMPONENTS[route])
            return

        if route in ("/", "/index.html"):
            try:
                html = INDEX_PATH.read_text(encoding="utf-8")
            except OSError:
                self._send(500, "fixture index.html missing", "text/plain; charset=utf-8")
                return
            self._send(200, html, "text/html; charset=utf-8")
            return

        if route == "/history":
            channel = query.get("channel", ["a"])[0] or "a"
            if channel not in CHANNELS:
                self._json(400, {"error": "unknown channel"})
                return
            cursor = query.get("cursor", [""])[0]
            payload = _history_payload(channel, cursor)
            if payload is None:
                self._json(400, {"error": "unknown cursor"})
                return
            self._json(200, payload)
            return

        if route == "/events":
            channel = query.get("channel", ["a"])[0] or "a"
            if channel not in CHANNELS:
                self._json(400, {"error": "unknown channel"})
                return
            after_raw = query.get("after", ["0"])[0] or "0"
            try:
                after = int(after_raw)
            except ValueError:
                self._json(400, {"error": "invalid after"})
                return
            if after < 0:
                after = 0
            self._json(200, _events_payload(channel, after))
            return

        if route == "/favicon.ico":
            self._send(204, b"", "image/x-icon")
            return

        if route == "/fixture-heartbeat":
            self._json(200, {"ok": True})
            return

        self._json(404, {"error": "not found"})


def make_server(port: int = 0) -> FixtureServer:
    """Bind only to loopback; choose an ephemeral port by default."""
    return FixtureServer(("127.0.0.1", int(port)), FixtureHandler)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Synthetic W6 web fixture")
    parser.add_argument("--port", type=int, default=0, help="port to bind on 127.0.0.1 (default: ephemeral)")
    args = parser.parse_args(argv)
    server = make_server(args.port)
    host, port = server.server_address[:2]
    print(f"http://{host}:{port}/", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
