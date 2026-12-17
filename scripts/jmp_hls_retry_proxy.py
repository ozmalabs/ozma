#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Loopback-only HLS proxy for native-player manifest readiness qualification."""

from __future__ import annotations

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import re
import threading
from urllib.parse import urlsplit, urljoin

import requests


class HlsMasterRetryProxy:
    """Forward only Jellyfin video paths and return one synthetic master 503."""

    def __init__(self, origin: str, *, behavior: str = "retry-503") -> None:
        parsed = urlsplit(origin)
        if (
            parsed.scheme not in {"http", "https"}
            or parsed.hostname not in {"127.0.0.1", "localhost", "::1"}
            or parsed.username is not None or parsed.password is not None
            or parsed.path not in ("", "/") or parsed.query or parsed.fragment
        ):
            raise ValueError("The upstream must be a loopback Jellyfin origin.")
        if behavior not in {"retry-503", "event-playlist"}:
            raise ValueError("The HLS readiness behavior is unsupported.")
        self.origin = origin.rstrip("/")
        self.behavior = behavior
        self._lock = threading.Lock()
        self._master_statuses: list[int] = []
        self._pending_playlist_statuses: list[int] = []
        self._pending_playlist_requests: list[str] = []
        self._forwarded_assets = 0
        self._observed_video_paths: list[str] = []
        self._master_target: str | None = None
        self._pending_playlist_path: str | None = None
        self._upstream_master_status: int | None = None
        self._ready_variant_status: int | None = None
        proxy = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, _format: str, *_args: object) -> None:
                return

            def do_HEAD(self) -> None:
                self._handle(head_only=True)

            def do_GET(self) -> None:
                self._handle(head_only=False)

            def _handle(self, *, head_only: bool) -> None:
                path = urlsplit(self.path).path
                lowered = path.casefold()
                if not (
                    lowered.startswith("/videos/")
                    or lowered.startswith("/emby/videos/")
                ):
                    self.send_error(404)
                    return
                with proxy._lock:
                    proxy._observed_video_paths.append(path)
                is_master = lowered.endswith("/master.m3u8")
                if is_master:
                    with proxy._lock:
                        first_master = not proxy._master_statuses
                        if first_master or proxy.behavior == "event-playlist":
                            status = 503 if proxy.behavior == "retry-503" else 200
                            proxy._master_statuses.append(status)
                    if first_master or proxy.behavior == "event-playlist":
                        if proxy.behavior == "retry-503":
                            proxy._send(self, 503, b"HLS package is preparing.", {
                                "Retry-After": "1",
                                "Cache-Control": "no-store",
                                "Content-Type": "text/plain; charset=utf-8",
                            }, head_only=head_only)
                        else:
                            master_target = self.path
                            path_prefix = path.rsplit("/", 1)[0]
                            pending_path = path_prefix + "/ozma-preparing/index.m3u8"
                            query = urlsplit(self.path).query
                            pending_target = pending_path + ("?" + query if query else "")
                            with proxy._lock:
                                proxy._master_target = master_target
                                proxy._pending_playlist_path = pending_path
                            body = (
                                "#EXTM3U\n#EXT-X-VERSION:3\n"
                                "#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=640x360\n"
                                + pending_target + "\n"
                            ).encode("utf-8")
                            proxy._send(self, 200, body, {
                                "Cache-Control": "no-store",
                                "Content-Type": "application/vnd.apple.mpegurl",
                            }, head_only=head_only)
                        return

                with proxy._lock:
                    pending_playlist_path = proxy._pending_playlist_path
                if (
                    proxy.behavior == "event-playlist"
                    and pending_playlist_path == path
                ):
                    forwarded_headers = {
                        key: value for key, value in self.headers.items()
                        if key.casefold() not in {
                            "host", "connection", "content-length", "proxy-connection",
                            "accept-encoding", "transfer-encoding",
                        }
                    }
                    with proxy._lock:
                        proxy._pending_playlist_requests.append(path)
                        if head_only:
                            poll_number = 0
                        else:
                            proxy._pending_playlist_statuses.append(200)
                            poll_number = len(proxy._pending_playlist_statuses)
                    if poll_number <= 1:
                        ready_status, ready_body = proxy._ready_variant(
                            forwarded_headers=forwarded_headers
                        )
                        body = (
                            proxy._event_playlist(ready_body, first_segment_only=True)
                            if ready_status == 200 else None
                        )
                        response_status = ready_status if body is not None else 502
                        with proxy._lock:
                            proxy._ready_variant_status = ready_status
                    else:
                        response_status, body = proxy._ready_variant(
                            forwarded_headers=forwarded_headers
                        )
                        if response_status == 200:
                            event_body = proxy._event_playlist(body, first_segment_only=False)
                            if event_body is None:
                                response_status = 502
                                body = b""
                            else:
                                body = event_body
                        with proxy._lock:
                            proxy._ready_variant_status = response_status
                    proxy._send(self, response_status, body, {
                        "Cache-Control": "no-store",
                        "Content-Type": "application/vnd.apple.mpegurl",
                    }, head_only=head_only)
                    return

                forwarded_headers = {
                    key: value for key, value in self.headers.items()
                    if key.casefold() not in {
                        "host", "connection", "content-length", "proxy-connection",
                        "accept-encoding", "transfer-encoding",
                    }
                }
                forwarded_headers["Accept-Encoding"] = "identity"
                try:
                    upstream = requests.request(
                        "HEAD" if head_only else "GET",
                        urljoin(proxy.origin + "/", self.path),
                        headers=forwarded_headers,
                        timeout=(5, 120),
                        allow_redirects=False,
                        stream=True,
                    )
                except requests.RequestException:
                    self.send_error(502)
                    return
                with upstream:
                    if is_master:
                        with proxy._lock:
                            proxy._master_statuses.append(upstream.status_code)
                    else:
                        with proxy._lock:
                            proxy._forwarded_assets += 1
                    self.send_response(upstream.status_code)
                    blocked = {
                        "connection", "keep-alive", "proxy-authenticate",
                        "proxy-authorization", "te", "trailers", "transfer-encoding",
                        "upgrade", "content-encoding",
                    }
                    for key, value in upstream.headers.items():
                        if key.casefold() not in blocked and key.casefold() != "content-length":
                            self.send_header(key, value)
                    if "Content-Length" in upstream.headers:
                        self.send_header("Content-Length", upstream.headers["Content-Length"])
                    self.send_header("Connection", "close")
                    self.end_headers()
                    if not head_only:
                        try:
                            for chunk in upstream.iter_content(64 * 1024):
                                if chunk:
                                    self.wfile.write(chunk)
                        except (BrokenPipeError, ConnectionResetError):
                            return

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._server.daemon_threads = True
        self.origin_url = f"http://127.0.0.1:{self._server.server_port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    @staticmethod
    def _send(
        handler: BaseHTTPRequestHandler,
        status: int,
        body: bytes,
        headers: dict[str, str],
        *,
        head_only: bool,
    ) -> None:
        handler.send_response(status)
        for key, value in headers.items():
            handler.send_header(key, value)
        handler.send_header("Content-Length", str(len(body)))
        handler.send_header("Connection", "close")
        handler.end_headers()
        if not head_only:
            handler.wfile.write(body)

    def _ready_variant(self, *, forwarded_headers: dict[str, str]) -> tuple[int, bytes]:
        with self._lock:
            master_target = self._master_target
        if master_target is None:
            return 503, b""
        try:
            master = requests.get(
                urljoin(self.origin + "/", master_target),
                headers={**forwarded_headers, "Accept-Encoding": "identity"},
                timeout=(5, 120), allow_redirects=False,
            )
        except requests.RequestException:
            return 502, b""
        with master:
            with self._lock:
                self._upstream_master_status = master.status_code
            if master.status_code != 200:
                return master.status_code, master.content
            master_url = urljoin(self.origin + "/", master_target)
            variant_target = None
            lines = master.text.splitlines()
            for index, line in enumerate(lines[:-1]):
                if line.startswith("#EXT-X-STREAM-INF:"):
                    variant_target = urljoin(master_url, lines[index + 1].strip())
                    break
            if variant_target is None:
                return 502, b""
        try:
            variant = requests.get(
                variant_target,
                headers={**forwarded_headers, "Accept-Encoding": "identity"},
                timeout=(5, 120), allow_redirects=False,
            )
        except requests.RequestException:
            return 502, b""
        with variant:
            if variant.status_code != 200:
                return variant.status_code, variant.content
            rewritten_lines: list[str] = []
            variant_url = variant.url
            for line in variant.text.splitlines():
                stripped = line.strip()
                if not stripped:
                    rewritten_lines.append(line)
                elif stripped.startswith("#"):
                    def rewrite_uri(match: re.Match[str]) -> str:
                        absolute = urljoin(variant_url, match.group(1))
                        parsed = urlsplit(absolute)
                        target = self.origin_url + parsed.path
                        if parsed.query:
                            target += "?" + parsed.query
                        return f'URI="{target}"'
                    rewritten_lines.append(re.sub(r'URI="([^"]+)"', rewrite_uri, line))
                else:
                    absolute = urljoin(variant_url, stripped)
                    parsed = urlsplit(absolute)
                    target = self.origin_url + parsed.path
                    if parsed.query:
                        target += "?" + parsed.query
                    rewritten_lines.append(target)
            return 200, ("\n".join(rewritten_lines) + "\n").encode("utf-8")

    @staticmethod
    def _event_playlist(body: bytes, *, first_segment_only: bool) -> bytes | None:
        """Return a valid growing EVENT playlist from a ready media playlist."""
        try:
            lines = body.decode("utf-8").splitlines()
        except UnicodeDecodeError:
            return None
        first_uri = next(
            (index for index, line in enumerate(lines)
             if line.strip() and not line.lstrip().startswith("#")),
            None,
        )
        if first_uri is None or not any(line.startswith("#EXTINF:") for line in lines[:first_uri]):
            return None
        if first_segment_only:
            lines = lines[:first_uri + 1]
        lines = [
            "#EXT-X-PLAYLIST-TYPE:EVENT" if line == "#EXT-X-PLAYLIST-TYPE:VOD"
            else line for line in lines if line != "#EXT-X-ENDLIST"
        ]
        if not any(line == "#EXT-X-PLAYLIST-TYPE:EVENT" for line in lines):
            insert_at = next(
                (index + 1 for index, line in enumerate(lines)
                 if line.startswith("#EXT-X-TARGETDURATION:")),
                1,
            )
            lines.insert(insert_at, "#EXT-X-PLAYLIST-TYPE:EVENT")
        if first_segment_only:
            return ("\n".join(lines) + "\n").encode("utf-8")
        lines.append("#EXT-X-ENDLIST")
        return ("\n".join(lines) + "\n").encode("utf-8")

    def start(self) -> None:
        self._thread.start()

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=5)

    def report(self) -> dict[str, object]:
        with self._lock:
            statuses = list(self._master_statuses)
            forwarded_assets = self._forwarded_assets
        return {
            "first_master_status": statuses[0] if statuses else None,
            "master_statuses": statuses,
            "master_retry_observed": len(statuses) >= 2,
            "readiness_behavior": self.behavior,
            "pending_playlist_statuses": list(self._pending_playlist_statuses),
            "pending_playlist_requests": list(self._pending_playlist_requests),
            "upstream_master_status": self._upstream_master_status,
            "ready_variant_status": self._ready_variant_status,
            "forwarded_asset_requests": forwarded_assets,
            "observed_video_paths": list(self._observed_video_paths),
        }
