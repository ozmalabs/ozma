"""Loopback fault-injection server for E2.

The unmodified W6 site is served by delegating ordinary routes to the
original ``fixture.FixtureHandler``.  Recovery-only harness pages live under
``/e2/`` and never modify the W6 source files.  Every request is recorded
independently at the server with method, safe target, profile cookie and
fault label; response bodies are not stored.
"""

from __future__ import annotations

from dataclasses import dataclass, field
import json
from pathlib import Path
import socket
import sys
import threading
import time
from urllib.parse import parse_qs, urlsplit

HERE = Path(__file__).resolve().parent
PILOT_ROOT = HERE.parent.parent
if str(PILOT_ROOT) not in sys.path:
    sys.path.insert(0, str(PILOT_ROOT))

import fixture as w6fixture  # noqa: E402

from e2_common import (  # noqa: E402
    COMPONENT_DIR,
    CONTENT_MARKER,
    SECRET_MARKER,
    W6_COMPONENT_PATHS,
)


@dataclass
class Reply:
    status: int | None = 200
    body: bytes | str = b""
    content_type: str = "application/json; charset=utf-8"
    headers: dict[str, str] = field(default_factory=dict)
    cache_control: str = "no-store"
    delay: float = 0.0
    gate: threading.Event | None = None
    gate_timeout: float = 20.0
    drop_connection: bool = False
    label: str | None = None


def _parse_cookie(header: str | None) -> dict[str, str]:
    result = {}
    if not header:
        return result
    for part in header.split(";"):
        if "=" not in part:
            continue
        name, value = part.split("=", 1)
        result[name.strip()] = value.strip()
    return result


class E2Server(w6fixture.FixtureServer):
    def __init__(self, server_address, handler_class):
        super().__init__(server_address, handler_class)
        self.log: list[dict] = []
        self._log_lock = threading.Lock()
        self.interceptor = None
        self.asset_overrides: dict[str, bytes] = {}
        self.asset_versions = {"worker": 1, "lazy": 1}
        self.post_count = 0
        self._post_lock = threading.Lock()

    # Keep the base fixture's own path list populated through log_request.
    def record(self, target: str) -> None:  # noqa: D401 - base hook
        return None

    def log_request(self, handler, record: dict | None = None) -> dict:
        split = urlsplit(handler.path)
        cookies = _parse_cookie(handler.headers.get("Cookie"))
        target = handler.path
        rec = record or {
            "seq": 0,
            "method": handler.command,
            "target": target,
            "route": split.path,
            "query": {k: v for k, v in parse_qs(split.query, keep_blank_values=True).items()},
            "profile": cookies.get("e2_profile", ""),
            "tenant_cookie": cookies.get("e2_tenant", ""),
            "grant_cookie": cookies.get("e2_grant", ""),
            "has_secret_cookie": "e2_secret" in cookies,
            "body_bytes": 0,
            "fault_label": None,
            "response_status": None,
        }
        with self._log_lock:
            rec["seq"] = len(self.log) + 1
            self.log.append(rec)
            self.requests.append(target)
        return rec

    def reset_log(self) -> None:
        with self._log_lock:
            self.log.clear()
            self.requests.clear()

    def targets(self, method: str | None = None) -> list[str]:
        with self._log_lock:
            return [r["target"] for r in self.log if method is None or r["method"] == method]

    def count(self, method: str | None = None, target: str | None = None,
              route: str | None = None) -> int:
        with self._log_lock:
            total = 0
            for rec in self.log:
                if method is not None and rec["method"] != method:
                    continue
                if target is not None and rec["target"] != target:
                    continue
                if route is not None and rec["route"] != route:
                    continue
                total += 1
            return total

    def api_targets(self, *, include_page: bool = False) -> list[str]:
        with self._log_lock:
            result = []
            for rec in self.log:
                if rec["method"] != "GET":
                    continue
                route = rec["route"]
                if route in ("/history", "/events", "/e2/api/history",
                             "/e2/api/verify", "/e2/api/post"):
                    result.append(rec["target"])
                elif include_page:
                    result.append(rec["target"])
            return result


class E2Handler(w6fixture.FixtureHandler):
    server: E2Server

    def _send_with(self, status: int, body: bytes | str, content_type: str,
                   *, cache_control: str = "no-store",
                   extra_headers: dict[str, str] | None = None) -> None:
        data = body.encode("utf-8") if isinstance(body, str) else body
        try:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.send_header("Cache-Control", cache_control)
            # Seed a secret header; sanitized reports/artifacts must not carry it.
            self.send_header("X-E2-Secret", SECRET_MARKER)
            if extra_headers:
                for name, value in extra_headers.items():
                    self.send_header(name, value)
            self.end_headers()
            self.wfile.write(data)
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass

    def _send(self, status: int, body: bytes | str, content_type: str) -> None:  # base hook
        self._send_with(status, body, content_type, cache_control="no-store")

    def _apply_reply(self, reply: Reply, rec: dict) -> None:
        rec["fault_label"] = reply.label or rec.get("fault_label")
        if reply.gate is not None:
            reply.gate.wait(timeout=reply.gate_timeout)
        if reply.delay:
            time.sleep(reply.delay)
        if reply.drop_connection:
            rec["response_status"] = None
            try:
                self.connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            self.close_connection = True
            return
        if reply.status is None:
            rec["response_status"] = None
            self.close_connection = True
            return
        rec["response_status"] = reply.status
        self._send_with(
            reply.status,
            reply.body,
            reply.content_type,
            cache_control=reply.cache_control,
            extra_headers=reply.headers,
        )

    def _begin(self, method: str, body: bytes | None = None) -> tuple[bool, dict]:
        rec = self.server.log_request(self)
        if body is not None:
            rec["body_bytes"] = len(body)
        interceptor = self.server.interceptor
        if interceptor is not None:
            reply = interceptor(self, rec)
            if reply is not None:
                if isinstance(reply, Reply):
                    self._apply_reply(reply, rec)
                else:
                    raise TypeError("interceptor must return Reply or None")
                return False, rec
        return True, rec

    def _query_first(self, query: dict[str, list[str]], key: str, default: str = "") -> str:
        values = query.get(key)
        return values[0] if values else default

    def do_GET(self):  # noqa: N802
        proceed, rec = self._begin("GET")
        if not proceed:
            return
        split = urlsplit(self.path)
        route = split.path
        query = rec["query"]

        if route in PAGE_FILES:
            path = HERE / "fixtures" / PAGE_FILES[route]
            self._send_with(
                200,
                path.read_bytes(),
                "text/html; charset=utf-8",
                cache_control="max-age=0, private",
            )
            return

        if route == "/components/e2-worker.js":
            version = self.server.asset_versions.get("worker", 1)
            script = worker_script(version)
            self._send_with(200, script, "text/javascript; charset=utf-8")
            return

        if route in W6_COMPONENT_PATHS:
            if route in self.server.asset_overrides:
                self._send_with(
                    200,
                    self.server.asset_overrides[route],
                    w6fixture.COMPONENTS[route],
                )
                return
            # Fall through to the original fixture handler below.

        if route == "/e2/api/history":
            channel = self._query_first(query, "channel", "a")
            tenant = (
                self._query_first(query, "tenant")
                or rec["tenant_cookie"]
                or "demo"
            )
            profile = rec["profile"] or "default"
            revalidate = self._query_first(query, "revalidate") == "1"
            if revalidate:
                rows = [
                    {"id": 101, "revision": 2, "author": "Ada", "text": f"fresh-{channel}-101"},
                    {"id": 102, "revision": 2, "author": "Ada", "text": f"fresh-{channel}-102"},
                ]
            else:
                rows = [
                    {"id": 101, "revision": 1, "author": "Ada",
                     "text": f"{profile}-{tenant}-{channel}-101 {CONTENT_MARKER}"},
                    {"id": 102, "revision": 1, "author": "Ada",
                     "text": f"{profile}-{tenant}-{channel}-102 {CONTENT_MARKER}"},
                ]
            self._json(200, {
                "tenant": tenant,
                "channel": channel,
                "seq": 0,
                "rows": rows,
                "next": None,
            })
            return

        if route == "/e2/api/verify":
            target = self._query_first(query, "target")
            if target in ("row-3", "row-4"):
                self._json(200, {"ok": True, "target": target})
            else:
                self._json(403, {"ok": False, "error": "target not verified"})
            return

        if route == "/e2/api/post":
            self._json(200, {"ok": True, "received": 0})
            return

        # Unmodified W6 fixture behavior, including exact status/body/caching.
        super().do_GET()

    def _non_get(self):
        length_header = self.headers.get("Content-Length", "0") or "0"
        try:
            length = max(0, int(length_header))
        except ValueError:
            length = 0
        body = self.rfile.read(length) if length else b""
        proceed, rec = self._begin(self.command, body=body)
        if not proceed:
            return
        route = urlsplit(self.path).path
        if self.command == "POST" and route == "/e2/api/post":
            with self.server._post_lock:
                self.server.post_count += 1
                count = self.server.post_count
            self._json(200, {"ok": True, "accepted": count})
            return
        self._json(405, {"error": "method not allowed"})

    def do_POST(self):  # noqa: N802
        self._non_get()

    def do_PUT(self):  # noqa: N802
        self._non_get()

    def do_DELETE(self):  # noqa: N802
        self._non_get()

    def do_PATCH(self):  # noqa: N802
        self._non_get()


PAGE_FILES = {
    "/e2/lazy.html": "lazy.html",
    "/e2/worker.html": "worker.html",
    "/e2/lifecycle.html": "lifecycle.html",
    "/e2/b2.html": "b2.html",
    "/e2/full-site.html": "full-site.html",
}


def worker_script(version: int) -> str:
    if version == 2:
        return (
            "const VERSION = 'v2';\n"
            "self.onmessage = (event) => {\n"
            "  const rows = (event.data && event.data.rows) || [];\n"
            "  self.postMessage({\n"
            "    version: VERSION,\n"
            "    rows: rows.map((row) => ({id: row.id, revision: 1, author: 'Worker',\n"
            "      text: row.text + '-changed'})),\n"
            "  });\n"
            "};\n"
        )
    return (
        "const VERSION = 'v1';\n"
        "self.onmessage = (event) => {\n"
        "  const rows = (event.data && event.data.rows) || [];\n"
        "  self.postMessage({\n"
        "    version: VERSION,\n"
        "    rows: rows.map((row) => ({id: row.id, revision: 1, author: 'Worker',\n"
        "      text: row.text + '-' + VERSION})),\n"
        "  });\n"
        "};\n"
    )


def make_server(port: int = 0) -> E2Server:
    return E2Server(("127.0.0.1", int(port)), E2Handler)


class RunningServer:
    def __init__(self, port: int = 0):
        self.server = make_server(port)
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self.server

    def __exit__(self, exc_type, exc, tb):
        self.server.shutdown()
        self.thread.join(timeout=5)
        self.server.server_close()


def start_server() -> tuple[E2Server, threading.Thread]:
    server = make_server(0)
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
    thread.start()
    return server, thread


def stop_server(server: E2Server, thread: threading.Thread) -> None:
    server.shutdown()
    thread.join(timeout=5)
    server.server_close()
