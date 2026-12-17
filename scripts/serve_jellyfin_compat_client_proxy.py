#!/usr/bin/env python3
"""Expose the pinned local Jellyfin WebClient and Ozma API on one loopback origin.

Jellyfin Media Player resolves relative DirectStreamUrl values against the page
origin. This qualification-only proxy serves ``/`` and ``/web/*`` from the
local Jellyfin WebClient, and forwards all API/media paths to Ozma's isolated
compatibility fixture. It binds only to loopback and accepts no configurable
upstream paths or credentials.
"""

from __future__ import annotations

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import ipaddress
from urllib.parse import urlsplit

import httpx


HOP_HEADERS = {
    "connection", "keep-alive", "proxy-authenticate", "proxy-authorization",
    "te", "trailer", "transfer-encoding", "upgrade",
}
METHODS = ("GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS")
MAX_REQUEST_BODY = 2 * 1024 * 1024
STATIC_SUFFIXES = {
    ".css", ".eot", ".gif", ".ico", ".jpeg", ".jpg", ".js", ".json",
    ".map", ".png", ".svg", ".ttf", ".webmanifest", ".webp", ".woff", ".woff2",
}


def _loopback_origin(value: str, label: str) -> str:
    parsed = urlsplit(value)
    try:
        loopback = parsed.hostname is not None and ipaddress.ip_address(parsed.hostname).is_loopback
        port = parsed.port
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"{label} must be a loopback HTTP origin") from exc
    if (
        parsed.scheme != "http" or not loopback or port is None
        or parsed.username is not None or parsed.password is not None
        or parsed.path not in ("", "/") or parsed.query or parsed.fragment
    ):
        raise argparse.ArgumentTypeError(f"{label} must be a loopback HTTP origin")
    return f"http://{parsed.hostname}:{port}"


class CompatClientProxy(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def make_handler(api_origin: str, web_origin: str):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, _format: str, *_args: object) -> None:
            pass

        def _forward(self) -> None:
            if self.headers.get("Upgrade", "").casefold() == "websocket":
                self.send_error(501, "WebSocket forwarding is not part of this HTTP qualification proxy")
                return

            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self.send_error(400, "Invalid request length")
                return
            if length < 0 or length > MAX_REQUEST_BODY:
                self.send_error(413, "Qualification request body is too large")
                return
            body = self.rfile.read(length) if length else None

            parsed = urlsplit(self.path)
            path = parsed.path
            is_web = (
                path in {"/", "/web", "/web/"} or path.startswith("/web/")
                or any(path.casefold().endswith(suffix) for suffix in STATIC_SUFFIXES)
            )
            origin = web_origin if is_web else api_origin
            if path in {"/", "/web"}:
                upstream_path = "/web/"
            elif is_web and not path.startswith("/web/"):
                upstream_path = "/web" + path
                if parsed.query:
                    upstream_path += "?" + parsed.query
            else:
                upstream_path = self.path
            url = origin + upstream_path

            headers = {
                key: value for key, value in self.headers.items()
                if key.casefold() not in HOP_HEADERS | {"host", "content-length"}
            }
            headers["Host"] = self.server.server_address[0] + f":{self.server.server_address[1]}"
            headers["X-Forwarded-For"] = "127.0.0.1"
            headers["X-Forwarded-Proto"] = "http"
            if body is not None:
                headers["Content-Length"] = str(length)

            try:
                with httpx.Client(
                    trust_env=False,
                    timeout=httpx.Timeout(connect=5, read=60, write=10, pool=5),
                    follow_redirects=False,
                ) as client:
                    with client.stream(self.command, url, headers=headers, content=body) as response:
                        self.send_response(response.status_code)
                        for key, value in response.headers.items():
                            if key.casefold() in HOP_HEADERS | {"content-length", "date", "server"}:
                                continue
                            self.send_header(key, value)
                        if "content-length" in response.headers:
                            self.send_header("Content-Length", response.headers["content-length"])
                        self.send_header("Connection", "close")
                        self.end_headers()
                        if self.command != "HEAD":
                            for block in response.iter_raw():
                                self.wfile.write(block)
                self.close_connection = True
            except (httpx.HTTPError, OSError):
                self.send_error(502, "Qualification upstream is unavailable")

    for method in METHODS:
        setattr(Handler, f"do_{method}", Handler._forward)
    return Handler


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=18767)
    parser.add_argument("--api-origin", default="http://127.0.0.1:18765")
    parser.add_argument("--web-origin", default="http://127.0.0.1:8096")
    args = parser.parse_args()
    try:
        if not ipaddress.ip_address(args.host).is_loopback:
            parser.error("The qualification proxy must bind to a loopback address.")
    except ValueError:
        parser.error("The qualification proxy host must be a loopback IP address.")
    if not 1 <= args.port <= 65535:
        parser.error("The qualification proxy port must be between 1 and 65535.")
    api_origin = _loopback_origin(args.api_origin, "--api-origin")
    web_origin = _loopback_origin(args.web_origin, "--web-origin")
    server = CompatClientProxy((args.host, args.port), make_handler(api_origin, web_origin))
    print(f"Jellyfin compatibility client proxy listening on http://{args.host}:{args.port}", flush=True)
    try:
        server.serve_forever(poll_interval=0.2)
    except KeyboardInterrupt:
        pass
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
