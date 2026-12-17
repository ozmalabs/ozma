#!/usr/bin/env python3
"""Serve JMP's packaged MPV extensions over loopback and repair file URLs."""

from __future__ import annotations

import argparse
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import signal
import threading
import time
from typing import Any
from urllib.parse import urlsplit
import urllib.request

try:
    import websocket
except ImportError as exc:
    raise SystemExit("Install websocket-client to run the JMP extension bridge.") from exc


class _QuietStaticHandler(SimpleHTTPRequestHandler):
    def log_message(self, _format: str, *_args: object) -> None:
        pass


def _targets(port: int) -> list[dict[str, Any]]:
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2) as response:
        result = json.load(response)
    return [row for row in result if isinstance(row, dict) and row.get("type") == "page"]


def _patch_page(page: dict[str, Any], extension_url: str) -> bool:
    try:
        client = websocket.create_connection(
            page["webSocketDebuggerUrl"], suppress_origin=True, timeout=4,
        )
    except (KeyError, OSError, websocket.WebSocketException):
        return False
    message_id = 0

    def call(method: str, params: dict[str, Any] | None = None, timeout: float = 8) -> dict[str, Any]:
        nonlocal message_id
        message_id += 1
        current_id = message_id
        client.send(json.dumps({"id": current_id, "method": method, "params": params or {}}))
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            message = json.loads(client.recv())
            if message.get("id") != current_id:
                continue
            if "error" in message:
                raise RuntimeError(message["error"].get("message", "CDP command failed"))
            return message.get("result", {})
        raise TimeoutError(f"CDP command timed out: {method}")

    def evaluate(expression: str, *, await_promise: bool = False) -> Any:
        result = call("Runtime.evaluate", {
            "expression": expression,
            "awaitPromise": await_promise,
            "returnByValue": True,
        }, timeout=20)
        if result.get("exceptionDetails"):
            raise RuntimeError("JMP page evaluation failed")
        return result.get("result", {}).get("value")

    try:
        call("Runtime.enable")
        state_raw = evaluate("JSON.stringify({url:location.href,path:window.jmpInfo?.scriptPath||null,"
                              "player:window.__ozmaPlaybackManager?.getPlayerInfo()?.name||null})")
        if not state_raw:
            return False
        state = json.loads(state_raw)
        page_url = urlsplit(state.get("url", ""))
        extension_path = urlsplit(state.get("path", ""))
        if page_url.scheme not in {"http", "https"} or not page_url.path.startswith("/web/"):
            return False
        if extension_path.scheme != "file":
            return False
        if state.get("player"):
            print("JMP extension path needs repair, but playback is active; leaving this page untouched.", flush=True)
            return False

        call("Page.enable")
        preload = (
            "Object.defineProperty(window,'jmpInfo',{configurable:true,set(v){"
            "try{v.scriptPath=" + json.dumps(extension_url) + "}catch(e){};"
            "Object.defineProperty(window,'jmpInfo',{value:v,writable:true,configurable:true})}});"
        )
        identifier = call(
            "Page.addScriptToEvaluateOnNewDocument", {"source": preload},
        ).get("identifier")
        if not identifier:
            return False
        patched = False
        try:
            call("Page.reload", {"ignoreCache": True})
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                time.sleep(0.2)
                ready_raw = evaluate("JSON.stringify({path:window.jmpInfo?.scriptPath||null,"
                                     "player:window.__ozmaPlaybackManager?.getPlayerInfo()?.name||null})")
                if not ready_raw:
                    continue
                ready = json.loads(ready_raw)
                if ready.get("path") == extension_url:
                    if ready.get("player"):
                        return False
                    plugins_raw = evaluate(
                        "(async()=>{let ok=true;for(const p of ['mpvVideoPlayer','mpvAudioPlayer']){"
                        "try{const c=await window[p]();ok=ok&&typeof c==='function'}catch(e){ok=false}}"
                        "return JSON.stringify({pluginsReady:ok})})()",
                        await_promise=True,
                    )
                    if plugins_raw and json.loads(plugins_raw).get("pluginsReady"):
                        patched = True
                        print("Repaired idle JMP page: bundled MPV extensions load through loopback.", flush=True)
                        return True
            print("JMP extension path repair did not complete before timeout.", flush=True)
            return False
        finally:
            if not patched:
                call("Page.removeScriptToEvaluateOnNewDocument", {"identifier": identifier})
    except (OSError, RuntimeError, TimeoutError, ValueError, json.JSONDecodeError):
        return False
    finally:
        client.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--debugging-port", type=int,
        default=int(os.environ.get("QTWEBENGINE_REMOTE_DEBUGGING", "18766")),
    )
    parser.add_argument(
        "--extension-dir", type=Path,
        default=Path("/usr/share/jellyfinmediaplayer/web-client/extension"),
    )
    parser.add_argument("--poll-seconds", type=float, default=1.0)
    parser.add_argument("--once", action="store_true", help="exit after repairing one page")
    args = parser.parse_args()
    if not 1 <= args.debugging_port <= 65535 or not 0.2 <= args.poll_seconds <= 30:
        parser.error("Debugging port or polling interval is outside its supported range.")
    extension_dir = args.extension_dir.expanduser().resolve(strict=True)
    for name in ("mpvVideoPlayer.js", "mpvAudioPlayer.js"):
        if not (extension_dir / name).is_file():
            parser.error(f"Installed MPV extension is missing: {name}")

    server = ThreadingHTTPServer(
        ("127.0.0.1", 0), partial(_QuietStaticHandler, directory=str(extension_dir)),
    )
    server.daemon_threads = True
    server_thread = threading.Thread(target=server.serve_forever, daemon=True)
    server_thread.start()
    extension_url = f"http://127.0.0.1:{server.server_port}/"
    stop = threading.Event()
    signal.signal(signal.SIGINT, lambda _signum, _frame: stop.set())
    signal.signal(signal.SIGTERM, lambda _signum, _frame: stop.set())
    print(f"JMP extension bridge listening at {extension_url}", flush=True)
    try:
        while not stop.is_set():
            try:
                pages = _targets(args.debugging_port)
            except (OSError, ValueError, json.JSONDecodeError):
                pages = []
            for page in pages:
                if _patch_page(page, extension_url):
                    if args.once:
                        return 0
            stop.wait(args.poll_seconds)
    finally:
        server.shutdown()
        server.server_close()
        server_thread.join(timeout=3)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
