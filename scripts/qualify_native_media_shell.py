#!/usr/bin/env python3
"""Load the production controller UI deep link in Chromium.

This checks the built SPA shell, asset serving, and client-side route hydration.
Media APIs are intentionally not configured; this is a UI delivery check, not
catalog, authorization, or playback qualification.
"""

from __future__ import annotations

from pathlib import Path
import socket
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "controller"))

try:
    from playwright.sync_api import sync_playwright
except ImportError as exc:
    raise SystemExit("Install Python Playwright and its Chromium browser to run this qualification.") from exc

from api import build_app
from auth import AuthConfig
from scenarios import ScenarioManager
from state import AppState
import uvicorn


def main() -> None:
    ui_index = ROOT / "controller" / "static" / "ui" / "index.html"
    if not ui_index.is_file():
        raise SystemExit("Build controller/ui first with: npm --prefix controller/ui run build")
    candidates = sorted(
        (Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux64/chrome"),
    )
    if not candidates:
        raise SystemExit("A cached Playwright Chromium executable is required.")

    with tempfile.TemporaryDirectory(prefix="ozma-media-shell-") as temporary:
        state = AppState()
        app = build_app(
            state, ScenarioManager(Path(temporary) / "scenarios.json", state),
            auth_config=AuthConfig(enabled=False),
        )
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(128)
        port = listener.getsockname()[1]
        server = uvicorn.Server(uvicorn.Config(app, log_level="error", lifespan="off"))
        thread = threading.Thread(target=lambda: server.run(sockets=[listener]), daemon=True)
        thread.start()
        try:
            deadline = time.monotonic() + 15
            while not server.started and time.monotonic() < deadline:
                time.sleep(0.05)
            if not server.started:
                raise SystemExit("The local controller did not start within 15 seconds.")

            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(
                    executable_path=str(candidates[-1]), headless=True, args=["--no-sandbox"],
                )
                try:
                    page = browser.new_page()
                    page_errors: list[str] = []
                    page.on("pageerror", lambda error: page_errors.append(str(error)))
                    response = page.goto(
                        f"http://127.0.0.1:{port}/ui/media",
                        wait_until="domcontentloaded", timeout=15_000,
                    )
                    if response is None or response.status != 200:
                        raise SystemExit("The controller did not serve /ui/media successfully.")
                    page.get_by_role("heading", name="Media").wait_for(timeout=15_000)
                    if page_errors:
                        raise SystemExit("The media route raised browser errors: " + "; ".join(page_errors))
                    print(f"Chromium: {browser.version}")
                    print("Controller /ui/media: HTTP 200; Media heading rendered; no page errors.")
                    print("Media APIs are unconfigured in this UI shell qualification.")
                finally:
                    browser.close()
        finally:
            server.should_exit = True
            thread.join(timeout=5)
            listener.close()


if __name__ == "__main__":
    main()
