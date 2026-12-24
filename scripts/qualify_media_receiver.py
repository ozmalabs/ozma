#!/usr/bin/env python3
"""Qualify the managed Kodi receiver through the real UI on loopback.

This uses only temporary synthetic state: an FFmpeg-generated H.264/AAC MP4
registered through the production ``ozma-local`` library scanner, a temporary
media index and named viewer, the real authenticated ``build_app`` controller
with ``OZMA_MEDIA_KODI_DEVICE_ID`` enabled, and a loopback fake Kodi JSON-RPC
server.  Chromium signs in through the real UI login form and operates the
compiled ``/ui/media`` managed receiver panel.  No real device, provider, or
external URL is contacted and no client bearer/session secret is printed.
"""

from __future__ import annotations

import base64
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.client import HTTPConnection, HTTPException
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import quote, unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]


def _ensure_playwright():
    try:
        from playwright.sync_api import sync_playwright  # noqa: PLC0415
        return sync_playwright
    except ImportError:
        pass
    if os.environ.get("OZMA_QUALIFY_RECEIVER_REEXEC") != "1":
        current = Path(sys.executable).resolve()
        for candidate in (shutil.which("python3"), "/usr/bin/python3"):
            if not candidate:
                continue
            candidate_path = Path(candidate).resolve()
            if candidate_path == current:
                continue
            probe = subprocess.run(
                [candidate, "-c", "import playwright.sync_api, fastapi, uvicorn"],
                capture_output=True, text=True, timeout=20,
            )
            if probe.returncode == 0:
                os.environ["OZMA_QUALIFY_RECEIVER_REEXEC"] = "1"
                os.execv(candidate, [candidate, str(Path(__file__).resolve()), *sys.argv[1:]])
    raise SystemExit("Python Playwright with a cached Chromium browser is required.")


_ensure_playwright()
sys.path.insert(0, str(ROOT / "scripts"))
import qualify_media_intent as qmi  # noqa: E402

from api import build_app  # noqa: E402
from auth import MEDIA_CONTENT_AUDIENCE, AuthConfig, verify_jwt  # noqa: E402
from media_index import MediaIndex  # noqa: E402
from media_library import register_local_library  # noqa: E402
from media_playback import PlaybackOwnerRegistry  # noqa: E402
from media_router import MediaRouter, MediaRouterConfig  # noqa: E402
from scenarios import ScenarioManager  # noqa: E402
from state import AppState  # noqa: E402
from transport import IdentityKeyPair  # noqa: E402
from users import UserManager  # noqa: E402

DEVICE_ID = "kodi-qualification"
TARGET = "lounge"
KODI_USER = "kodi-qualification"
KODI_PASSWORD = "kodi-qualification-password"
FIXTURE_TITLE = "Receiver Qualification Fixture"
EFFECT_METHODS = frozenset({
    "Player.Open", "Player.PlayPause", "Player.Seek", "Player.Stop",
})
FORBIDDEN_CLIENT_SECRET_MARKERS = (
    "lease_token", "Cookie", "ozma_media_content", "ticket",
)


def _kodi_time(seconds: float) -> dict:
    total_ms = int(round(seconds * 1000))
    return {
        "hours": total_ms // 3_600_000,
        "minutes": (total_ms % 3_600_000) // 60_000,
        "seconds": (total_ms % 60_000) // 1000,
        "milliseconds": total_ms % 1000,
    }


class FakeKodiBackend:
    """Thread-safe in-memory Kodi JSON-RPC state (no real Kodi)."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._calls: list[tuple[str, dict]] = []
        self._active: dict[int, dict] = {}
        self._next_player_id = 7
        self._content_request: tuple[str, str] | None = None
        self._auth_ok = True

    def handle(self, payload: dict, authorization: str | None) -> dict:
        method = payload.get("method")
        params = payload.get("params") or {}
        expected_auth = "Basic " + base64.b64encode(
            f"{KODI_USER}:{KODI_PASSWORD}".encode("utf-8"),
        ).decode("ascii")
        with self._lock:
            if authorization != expected_auth:
                self._auth_ok = False
            self._calls.append((str(method), dict(params)))
            try:
                result = self._result_locked(str(method), params)
                return {"jsonrpc": "2.0", "id": payload.get("id"), "result": result}
            except Exception:
                return {
                    "jsonrpc": "2.0",
                    "id": payload.get("id"),
                    "error": {"code": -32603, "message": "fake Kodi failure"},
                }

    def _result_locked(self, method: str, params: dict):
        if method == "Player.GetActivePlayers":
            return [
                {"playerid": player_id, "type": info["type"]}
                for player_id, info in sorted(self._active.items())
            ]
        if method == "Player.GetItem":
            info = self._active[params["playerid"]]
            return {
                "item": {
                    "id": info.get("id", 0),
                    "type": info.get("item_type", "unknown"),
                    "title": info.get("title", "Granted offer"),
                    "file": info["file"],
                },
            }
        if method == "Player.GetProperties":
            info = self._active[params["playerid"]]
            return {
                "time": _kodi_time(info["position"]),
                "totaltime": _kodi_time(info.get("duration", 120.0)),
                "speed": info["speed"],
            }
        if method == "Player.Open":
            file_value = params["item"]["file"]
            url, _, options = file_value.partition("|")
            if not options.startswith("Cookie=ozma_media_content%3D"):
                raise ValueError("Player.Open file did not carry the expected content cookie")
            self._content_request = (url, unquote(options.removeprefix("Cookie=")))
            for existing_id in [
                player_id
                for player_id, info in self._active.items()
                if info["type"] == "video"
            ]:
                self._active.pop(existing_id)
            player_id = self._next_player_id
            self._next_player_id += 1
            self._active[player_id] = {
                "type": "video",
                "item_type": "unknown",
                "id": 0,
                "title": "Granted offer",
                "file": file_value,
                "position": 12.0,
                "duration": 120.0,
                "speed": 1,
            }
            return "OK"
        if method == "Player.PlayPause":
            info = self._active[params["playerid"]]
            info["speed"] = 1 if params["play"] else 0
            return {"speed": info["speed"]}
        if method == "Player.Seek":
            info = self._active[params["playerid"]]
            value = params["value"]
            time_value = value["time"] if isinstance(value, dict) and "time" in value else value
            info["position"] = (
                float(time_value.get("hours", 0)) * 3600
                + float(time_value.get("minutes", 0)) * 60
                + float(time_value.get("seconds", 0))
                + float(time_value.get("milliseconds", 0)) / 1000
            )
            return {"time": _kodi_time(info["position"])}
        if method == "Player.Stop":
            self._active.pop(params["playerid"], None)
            return "OK"
        if method == "GUI.GetProperties":
            return {"currentwindow": {"id": 10000}}
        if method in {"Input.Back", "Input.Home"}:
            return "OK"
        raise ValueError(f"unsupported fake Kodi method: {method}")

    def effect_calls(self) -> list[str]:
        with self._lock:
            return [method for method, _params in self._calls if method in EFFECT_METHODS]

    def calls_copy(self) -> list[tuple[str, dict]]:
        with self._lock:
            return [(method, dict(params)) for method, params in self._calls]

    def retarget_active_video(self, origin: str) -> None:
        with self._lock:
            for info in self._active.values():
                if info["type"] == "video":
                    info["file"] = (
                        f"{origin}/api/v1/media/offers/offer:other/content"
                    )

    def content_request(self) -> tuple[str, str] | None:
        with self._lock:
            return self._content_request

    def auth_ok(self) -> bool:
        with self._lock:
            return self._auth_ok


def _check_receiver_content(
    backend: FakeKodiBackend, port: int, offer_id: str, source: Path,
    media_key: IdentityKeyPair, controller_key: IdentityKeyPair,
) -> str:
    captured = backend.content_request()
    if not captured or not backend.auth_ok():
        raise SystemExit("Fake Kodi did not receive the expected cookie/auth request.")
    url, cookie = captured
    path = f"/api/v1/media/offers/{quote(offer_id, safe='')}/content"
    if url != f"http://127.0.0.1:{port}{path}":
        raise SystemExit("Kodi content URL did not match the loopback controller and offer.")
    if not re.fullmatch(r"ozma_media_content=[A-Za-z0-9_.-]+", cookie):
        raise SystemExit("Unexpected Kodi content cookie format.")
    ticket = cookie.split("=", 1)[1]
    if verify_jwt(ticket, media_key.public_key, expected_audience=MEDIA_CONTENT_AUDIENCE) is None:
        raise SystemExit("Media key rejected the Kodi content ticket.")
    if verify_jwt(ticket, controller_key.public_key, expected_audience=MEDIA_CONTENT_AUDIENCE) is not None:
        raise SystemExit("Controller key accepted the Kodi content ticket.")

    # Direct connection to the known listener: no proxy lookup or redirect handling.
    connection = HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        connection.request("GET", path, headers={"Cookie": cookie, "Range": "bytes=32-95"})
        with connection.getresponse() as response:
            if response.status != 206:
                raise SystemExit(f"Kodi content range returned HTTP {response.status}, expected 206.")
            if response.getheader("Content-Range") != f"bytes 32-95/{source.stat().st_size}":
                raise SystemExit("Incorrect Kodi Content-Range.")
            with source.open("rb") as fixture:
                fixture.seek(32)
                expected = fixture.read(64)
            if len(expected) != 64 or response.read(65) != expected:
                raise SystemExit("Kodi content range did not match the synthetic MP4.")
    except (HTTPException, OSError) as exc:
        raise SystemExit(f"Kodi content read failed: {type(exc).__name__}.") from None
    finally:
        connection.close()
    print("Kodi ticket verified with media key and rejected by controller key; "
          "loopback HTTP 206 bytes 32-95 matched synthetic MP4.")
    return ticket


class FakeKodiHandler(BaseHTTPRequestHandler):
    backend: FakeKodiBackend

    def do_POST(self) -> None:  # noqa: N802
        try:
            length = int(self.headers.get("Content-Length", "0"))
            payload = json.loads(self.rfile.read(length).decode("utf-8"))
            response = self.backend.handle(payload, self.headers.get("Authorization"))
            data = json.dumps(response).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except Exception:
            data = json.dumps({
                "jsonrpc": "2.0", "id": None,
                "error": {"code": -32603, "message": "fake Kodi HTTP failure"},
            }).encode("utf-8")
            self.send_response(500)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    def log_message(self, _format, *_args) -> None:
        return


def _start_fake_kodi(backend: FakeKodiBackend):
    handler = type("BoundFakeKodiHandler", (FakeKodiHandler,), {"backend": backend})
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread, int(server.server_address[1])


def _attach_receiver_observer(page, store: dict) -> None:
    def on_request(request):
        path = urlsplit(request.url).path
        if not path.startswith("/api/v1/media/receiver"):
            return
        body = None
        if request.method == "POST":
            try:
                body = request.post_data_json
            except Exception:
                body = None
        store["requests"].append({
            "method": request.method,
            "path": path,
            "body": body,
        })

    def on_response(response):
        path = urlsplit(response.url).path
        if not path.startswith("/api/v1/media/receiver"):
            return
        try:
            text = response.text()
        except Exception as exc:
            text = f"<unreadable response: {type(exc).__name__}>"
        store["responses"].append({
            "method": response.request.method,
            "path": path,
            "status": response.status,
            "text": text,
        })

    page.on("request", on_request)
    page.on("response", on_response)


def _wait_visible_text(page, text: str, *, timeout_ms: int = 12_000) -> None:
    pattern = re.compile(re.escape(text))
    locator = page.get_by_text(pattern)
    deadline = time.monotonic() + timeout_ms / 1000
    while time.monotonic() < deadline:
        for index in range(min(locator.count(), 6)):
            try:
                if locator.nth(index).is_visible():
                    return
            except Exception:
                continue
        page.wait_for_timeout(100)
    body = page.locator("body").inner_text()[:800]
    raise SystemExit(f"Visible UI text {text!r} did not appear; page body: {body!r}")


def _wait_confirmed(page, state: str, *, position: str | None = None, timeout_ms: int = 12_000) -> str:
    deadline = time.monotonic() + timeout_ms / 1000
    last = ""
    while time.monotonic() < deadline:
        locator = page.locator(
            "p[role='status']:visible",
            has_text=re.compile(rf"Confirmed receiver feedback:\s*{re.escape(state)}"),
        )
        if locator.count() > 0:
            last = locator.first.inner_text()
            if position is None or position in last:
                return last
        page.wait_for_timeout(100)
    body = page.locator("body").inner_text()[:1000]
    raise SystemExit(
        f"Confirmed receiver feedback {state!r} (position {position!r}) did not appear; "
        f"last={last!r} body={body!r}"
    )


def _safe_response_text(response) -> str:
    try:
        text = response.text()
    except Exception:
        return ""
    return text[:1200]


def _click_receiver_control(page, button_name: str, expected_status: int = 200):
    button = page.get_by_role("button", name=button_name, exact=True)
    if not button.is_visible() or not button.is_enabled():
        raise SystemExit(f"Receiver button {button_name!r} was not enabled before click.")
    with page.expect_response(
        lambda response: (
            urlsplit(response.url).path == "/api/v1/media/receiver/control"
            and response.request.method == "POST"
        ),
        timeout=12_000,
    ) as response_info:
        button.click()
    response = response_info.value
    if response.status != expected_status:
        raise SystemExit(
            f"UI receiver control {button_name!r} returned HTTP {response.status}, "
            f"expected {expected_status}: {_safe_response_text(response)!r}"
        )
    try:
        payload = response.json()
    except Exception:
        payload = None
    return payload


def _main() -> None:
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise SystemExit("FFmpeg is required to generate the synthetic clip.")
    browser_candidates = sorted(
        (Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux64/chrome"),
    )
    if not browser_candidates:
        browser_candidates = sorted(
            (Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux/chrome"),
        )
    if not browser_candidates:
        raise SystemExit("A cached Playwright Chromium executable is required.")

    env_names = (
        "OZMA_MEDIA_SOURCE_ROOTS", "OZMA_MEDIA_PLAYBACK_DB",
        "OZMA_MEDIA_KODI_DEVICE_ID", "OZMA_MEDIA_KODI_TARGET",
        "OZMA_MEDIA_TARGET_DEFAULT", "OZMA_SEERR_API_KEY",
    )
    previous_env = {name: os.environ.get(name) for name in env_names}
    fake_server = None
    fake_thread = None
    listener = server = server_thread = None
    browser = None
    try:
        with tempfile.TemporaryDirectory(prefix="ozma-media-receiver-") as temporary:
            work = Path(temporary)
            source_root = work / "media"
            source_root.mkdir(mode=0o700)
            source = source_root / f"{FIXTURE_TITLE}.mp4"
            subprocess.run([
                ffmpeg, "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-t", "8", "-map", "0:v:0", "-map", "1:a:0",
                "-c:v", "libx264", "-preset", "ultrafast", "-crf", "28",
                "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k",
                "-movflags", "+faststart", "-y", str(source),
            ], check=True, timeout=60)
            source.chmod(0o600)

            os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(source_root)])
            os.environ.pop("OZMA_MEDIA_PLAYBACK_DB", None)
            os.environ.pop("OZMA_SEERR_API_KEY", None)
            os.environ["OZMA_MEDIA_KODI_DEVICE_ID"] = DEVICE_ID
            os.environ["OZMA_MEDIA_KODI_TARGET"] = TARGET
            os.environ["OZMA_MEDIA_TARGET_DEFAULT"] = TARGET

            index = MediaIndex(work / "media-index.sqlite")
            users = UserManager(work / "users.json")
            viewer = users.create_user(qmi.USERNAME, "Receiver Qualification Viewer", qmi.PASSWORD)
            register_local_library(index, qmi.PRINCIPAL_SCOPE, roots=(source_root,))
            offers = index.list_delivery_offers(qmi.PRINCIPAL_SCOPE)
            offer_by_title = {}
            for candidate in offers:
                item = index.get_catalog_item(
                    qmi.PRINCIPAL_SCOPE, candidate.provider, candidate.provider_item_id,
                )
                if item is not None:
                    offer_by_title[item.get("title")] = candidate
            if FIXTURE_TITLE not in offer_by_title:
                raise SystemExit(
                    f"Expected synthetic offer {FIXTURE_TITLE!r}; found {sorted(offer_by_title)}."
                )
            offer = offer_by_title[FIXTURE_TITLE]

            backend = FakeKodiBackend()
            fake_server, fake_thread, fake_port = _start_fake_kodi(backend)
            keypair = IdentityKeyPair.generate()
            media_keypair = IdentityKeyPair.generate()
            router = MediaRouter(MediaRouterConfig(
                kodi_url=f"http://127.0.0.1:{fake_port}",
                kodi_user=KODI_USER,
                kodi_password=KODI_PASSWORD,
                receiver_content_origin="http://127.0.0.1:1",
                default_target=TARGET,
            ))
            state = AppState()
            app = build_app(
                state,
                ScenarioManager(work / "scenarios.json", state),
                auth_config=AuthConfig(enabled=True),
                user_manager=users,
                jwt_keypair=keypair,
                media_ticket_keypair=media_keypair,
                media_router_runtime=(router, viewer.id),
            )
            app.state.media_catalog_runtime = (index, None, qmi.PRINCIPAL_SCOPE, viewer.id)
            app.state.media_index = index
            # Deterministic lease expiry without sleeping for the real TTL.
            clock = {"now": 1000.0}
            registry = PlaybackOwnerRegistry(clock=lambda: clock["now"])
            app.state.media_playback = registry
            listener, server, server_thread, port = qmi.start_controller(app)
            origin = f"http://127.0.0.1:{port}"
            router.config.receiver_content_origin = origin

            observations = qmi.create_observations()
            lease_secret_holder: dict[str, str | None] = {"value": None}
            media_status, media_headers, _body = qmi.api_request(origin, "GET", "/media")
            dedicated_media = (
                media_status == 200
                and "text/html" in media_headers.get("content-type", "").lower()
            )
            receiver_store = {"requests": [], "responses": []}
            print(
                f"Started real build_app controller at {origin} and loopback fake Kodi RPC "
                f"at http://127.0.0.1:{fake_port}; device={DEVICE_ID} target={TARGET} "
                f"offer={offer.offer_id}."
            )

            with qmi.sync_playwright() as playwright:
                browser, context, page = qmi.open_ui_media_page(
                    playwright, browser_candidates, origin, observations,
                    lease_secret_holder, dedicated_media=dedicated_media,
                    label="Receiver viewer",
                )
                _attach_receiver_observer(page, receiver_store)
                qmi.search_and_select_fixture(page, FIXTURE_TITLE)

                deadline = time.monotonic() + 20
                while time.monotonic() < deadline:
                    if page.get_by_text(f"Selected offer {offer.offer_id}", exact=True).count() > 0:
                        break
                    item_title = page.get_by_text(FIXTURE_TITLE, exact=True)
                    if item_title.count() > 0:
                        container = item_title.first.locator(
                            "xpath=ancestor::li[1] | ancestor::article[1] | ancestor::tr[1]"
                        )
                        item_play = container.get_by_role("button", name=re.compile(r"^Play$", re.I))
                        if item_play.count() > 0:
                            try:
                                if item_play.first.is_visible() and item_play.first.is_enabled():
                                    item_play.first.click()
                            except Exception:
                                pass
                    page.wait_for_timeout(250)
                else:
                    body_text = page.locator("body").inner_text()[:1200]
                    raise SystemExit(f"UI did not select the synthetic offer; body={body_text!r}")

                _wait_visible_text(page, "Managed Kodi receiver")
                _wait_visible_text(
                    page, f"Server-managed receiver: {DEVICE_ID} · target {TARGET}",
                )
                play_button = page.get_by_role("button", name=f"Play on {DEVICE_ID}", exact=True)
                play_deadline = time.monotonic() + 15
                while time.monotonic() < play_deadline and not play_button.is_enabled():
                    page.wait_for_timeout(100)
                if not play_button.is_enabled():
                    body_text = page.locator("body").inner_text()[:1200]
                    raise SystemExit(f"Receiver play button was not enabled; body={body_text!r}")

                # Discovery must not send effects; explicit play is a separate click.
                before_play_requests = list(receiver_store["requests"])
                if any(
                    request["method"] == "POST"
                    or request["path"] != "/api/v1/media/receiver"
                    for request in before_play_requests
                ):
                    raise SystemExit(
                        f"Receiver panel sent non-discovery traffic before explicit play: "
                        f"{before_play_requests!r}"
                    )
                if backend.effect_calls():
                    raise SystemExit(
                        f"Fake Kodi received effects before explicit play: {backend.effect_calls()}"
                    )

                with page.expect_response(
                    lambda response: (
                        urlsplit(response.url).path == "/api/v1/media/receiver/play"
                        and response.request.method == "POST"
                    ),
                    timeout=15_000,
                ) as play_info:
                    play_button.click()
                play_response = play_info.value
                if play_response.status != 200:
                    raise SystemExit(
                        f"UI receiver play returned HTTP {play_response.status}: "
                        f"{_safe_response_text(play_response)!r}"
                    )
                first_play = play_response.json()
                if (
                    first_play.get("offer_id") != offer.offer_id
                    or first_play.get("device_id") != DEVICE_ID
                    or first_play.get("owner_id") != f"receiver:{DEVICE_ID}"
                    or first_play.get("state") != "playing"
                    or first_play.get("confirmed") is not True
                    or first_play.get("feedback_available") is not True
                ):
                    raise SystemExit(f"Unexpected receiver play snapshot: {first_play!r}")
                first_handle = {
                    "session_id": first_play["session_id"],
                    "generation": first_play["generation"],
                }
                _wait_confirmed(page, "playing", position="0:12")
                if backend.effect_calls() != ["Player.Open"]:
                    raise SystemExit(
                        f"Explicit receiver play effect count mismatch: {backend.effect_calls()}"
                    )
                ticket = _check_receiver_content(
                    backend, port, offer.offer_id, source, media_keypair, keypair,
                )
                print(
                    "UI explicit play confirmed observed playing state "
                    f"(player={first_play.get('player_id')}, position=0:12, speed=1); "
                    "effects=['Player.Open']; fake Kodi authenticated and received cookie URL."
                )

                paused = _click_receiver_control(page, "Pause Kodi")
                if not isinstance(paused, dict) or paused.get("state") != "paused" or paused.get("speed") != 0:
                    raise SystemExit(f"Pause snapshot mismatch: {paused!r}")
                _wait_confirmed(page, "paused")
                if backend.effect_calls() != ["Player.Open", "Player.PlayPause"]:
                    raise SystemExit(f"Pause effect count mismatch: {backend.effect_calls()}")

                resumed = _click_receiver_control(page, "Resume Kodi")
                if not isinstance(resumed, dict) or resumed.get("state") != "playing" or resumed.get("speed") != 1:
                    raise SystemExit(f"Resume snapshot mismatch: {resumed!r}")
                _wait_confirmed(page, "playing")
                if backend.effect_calls() != [
                    "Player.Open", "Player.PlayPause", "Player.PlayPause",
                ]:
                    raise SystemExit(f"Resume effect count mismatch: {backend.effect_calls()}")

                seek_input = page.get_by_label("Kodi seek position in seconds")
                seek_input.fill("42")
                sought = _click_receiver_control(page, "Seek Kodi")
                if (
                    not isinstance(sought, dict)
                    or sought.get("position_ms") != 42_000
                    or sought.get("state") != "playing"
                ):
                    raise SystemExit(f"Seek snapshot mismatch: {sought!r}")
                _wait_confirmed(page, "playing", position="0:42")
                if backend.effect_calls() != [
                    "Player.Open", "Player.PlayPause", "Player.PlayPause", "Player.Seek",
                ]:
                    raise SystemExit(f"Seek effect count mismatch: {backend.effect_calls()}")
                print(
                    "UI pause -> resume -> seek(42s) confirmed observed states; effects="
                    f"{backend.effect_calls()}."
                )

                observed = _click_receiver_control(page, "Observe Kodi")
                if not isinstance(observed, dict) or observed.get("position_ms") != 42_000:
                    raise SystemExit(f"Observe snapshot mismatch: {observed!r}")
                effects_before_feedback_loss = backend.effect_calls()
                if effects_before_feedback_loss != [
                    "Player.Open", "Player.PlayPause", "Player.PlayPause", "Player.Seek",
                ]:
                    raise SystemExit("Observe sent an effect.")

                # Withdraw real Kodi feedback by changing the active item to a
                # different offer.  Observe is an observation, not a control
                # mutation: it returns HTTP 200 with explicit unknown/unconfirmed
                # feedback, and the UI must not display unknown as confirmed.
                backend.retarget_active_video(origin)
                unconfirmed = _click_receiver_control(page, "Observe Kodi")
                if not isinstance(unconfirmed, dict) or (
                    unconfirmed.get("active") is not True
                    or unconfirmed.get("confirmed") is not False
                    or unconfirmed.get("feedback_available") is not False
                    or unconfirmed.get("state") != "unknown"
                ):
                    raise SystemExit(f"Unknown observation snapshot mismatch: {unconfirmed!r}")
                if "detail" in unconfirmed:
                    raise SystemExit(
                        "Changed-item observe returned a control error instead of unknown observation: "
                        f"{unconfirmed!r}"
                    )
                _wait_visible_text(
                    page, "Waiting for confirmed receiver feedback; unconfirmed observations are not displayed.",
                )
                confirmed_locator = page.locator(
                    "p[role='status']:visible",
                    has_text=re.compile(r"Confirmed receiver feedback:"),
                )
                if confirmed_locator.count() != 0:
                    raise SystemExit(
                        "UI displayed unconfirmed receiver feedback after feedback withdrawal."
                    )
                if backend.effect_calls() != effects_before_feedback_loss:
                    raise SystemExit("Feedback-loss observe sent an effect.")

                def active_binding_matches_first_session() -> bool:
                    binding = registry.active_owner_binding(
                        principal_scope=qmi.PRINCIPAL_SCOPE,
                        principal_user_id=viewer.id,
                        owner_id=f"receiver:{DEVICE_ID}",
                    )
                    return (
                        binding is not None
                        and binding.session_id == first_handle["session_id"]
                        and binding.generation == first_handle["generation"]
                        and binding.offer_id == offer.offer_id
                    )

                # While the lease is still unexpired, an immediate duplicate play
                # must not take over potentially running playback.  Assert this
                # first with a separate authenticated API request that does not
                # use or mutate the UI session.
                viewer_token = qmi.login_token(origin, qmi.USERNAME, qmi.PASSWORD)
                api_conflict_status, _api_headers, api_conflict = qmi.api_request(
                    origin, "POST", "/api/v1/media/receiver/play", token=viewer_token,
                    body={"offer_id": offer.offer_id},
                )
                if api_conflict_status != 409 or not isinstance(api_conflict, dict) or (
                    api_conflict.get("detail", {}).get("code") != "media_receiver_conflict"
                ):
                    raise SystemExit(
                        "Immediate authenticated API play while lease was unexpired did not "
                        f"return 409 media_receiver_conflict: HTTP {api_conflict_status} {api_conflict!r}"
                    )
                api_conflict_text = json.dumps(api_conflict)
                if any(marker in api_conflict_text for marker in FORBIDDEN_CLIENT_SECRET_MARKERS) or ticket in api_conflict_text:
                    raise SystemExit("Duplicate-play conflict response exposed a client secret marker.")
                if not active_binding_matches_first_session():
                    raise SystemExit("Duplicate-play 409 changed the active session binding.")
                if backend.effect_calls() != effects_before_feedback_loss:
                    raise SystemExit(
                        "Duplicate-play 409 added a Kodi effect: "
                        f"{backend.effect_calls()}"
                    )
                print(
                    "Changed-item observe returned HTTP 200 unknown observation "
                    "(active=true, confirmed=false, feedback_available=false; not a stale control error); "
                    "UI hid unconfirmed feedback."
                )
                print(
                    "Immediate authenticated API play while lease was unexpired returned "
                    "HTTP 409 media_receiver_conflict; original session binding unchanged; no added effect."
                )

                # Now exercise a control against the changed Kodi item while the
                # lease is still unexpired.  This must be a distinct stale control
                # response (HTTP 409 media_receiver_stale_control), not an unknown
                # observation response, and must not send an effect.
                stale_response = _click_receiver_control(page, "Pause Kodi", expected_status=409)
                if not isinstance(stale_response, dict) or (
                    stale_response.get("detail", {}).get("code") != "media_receiver_stale_control"
                ):
                    raise SystemExit(f"Stale control error shape mismatch: {stale_response!r}")
                _wait_visible_text(
                    page,
                    "This receiver session is stale. Controls are disabled; start a new receiver session to continue.",
                )
                for button_name in ("Pause Kodi", "Resume Kodi", "Observe Kodi", "Stop Kodi", "Seek Kodi"):
                    if page.get_by_role("button", name=button_name, exact=True).is_enabled():
                        raise SystemExit(f"Stale UI left {button_name!r} enabled.")
                if page.get_by_label("Kodi seek position in seconds").is_enabled():
                    raise SystemExit("Stale UI left the seek input enabled.")
                if backend.effect_calls() != effects_before_feedback_loss:
                    raise SystemExit(
                        f"Stale control sent an effect: before={effects_before_feedback_loss} "
                        f"after={backend.effect_calls()}"
                    )
                if not active_binding_matches_first_session():
                    raise SystemExit("Stale control changed the still-unexpired session binding.")
                print(
                    "Changed-item pause control returned HTTP 409 media_receiver_stale_control; "
                    "UI disabled controls; original unexpired session retained; no added effect."
                )

                # The UI Play button is enabled after the stale response, but an
                # immediate explicit click must also be refused with 409 while the
                # old lease is unexpired.  No takeover and no duplicate effect.
                conflict_deadline = time.monotonic() + 10
                while time.monotonic() < conflict_deadline and not play_button.is_enabled():
                    page.wait_for_timeout(100)
                if not play_button.is_enabled():
                    raise SystemExit("Receiver play button was not enabled for unexpired conflict check.")
                with page.expect_response(
                    lambda response: (
                        urlsplit(response.url).path == "/api/v1/media/receiver/play"
                        and response.request.method == "POST"
                    ),
                    timeout=15_000,
                ) as ui_conflict_info:
                    play_button.click()
                ui_conflict_response = ui_conflict_info.value
                if ui_conflict_response.status != 409:
                    raise SystemExit(
                        "UI immediate play while lease was unexpired returned HTTP "
                        f"{ui_conflict_response.status}, expected 409: "
                        f"{_safe_response_text(ui_conflict_response)!r}"
                    )
                ui_conflict_payload = ui_conflict_response.json()
                if not isinstance(ui_conflict_payload, dict) or (
                    ui_conflict_payload.get("detail", {}).get("code") != "media_receiver_conflict"
                ):
                    raise SystemExit(
                        f"UI immediate play conflict shape mismatch: {ui_conflict_payload!r}"
                    )
                _wait_visible_text(page, "Receiver playback already has an exclusive owner")
                if not active_binding_matches_first_session():
                    raise SystemExit("UI immediate play 409 changed the active session binding.")
                if backend.effect_calls() != effects_before_feedback_loss:
                    raise SystemExit(
                        "UI immediate play 409 added a Kodi effect: "
                        f"{backend.effect_calls()}"
                    )
                print(
                    "UI immediate play while lease was unexpired returned HTTP 409 "
                    "media_receiver_conflict; no duplicate takeover; no added effect."
                )

                # Explicitly advance the test clock past the lease TTL, then a
                # fresh explicit UI play may acquire a new generation and be stopped.
                clock["now"] += registry.ttl_seconds + 1.0
                if registry.active_owner_binding(
                    principal_scope=qmi.PRINCIPAL_SCOPE,
                    principal_user_id=viewer.id,
                    owner_id=f"receiver:{DEVICE_ID}",
                ) is not None:
                    raise SystemExit("Test clock advance did not expire the active lease.")
                recovery_deadline = time.monotonic() + 10
                while time.monotonic() < recovery_deadline and not play_button.is_enabled():
                    page.wait_for_timeout(100)
                if not play_button.is_enabled():
                    raise SystemExit("Receiver play button was not re-enabled after lease expiry.")
                with page.expect_response(
                    lambda response: (
                        urlsplit(response.url).path == "/api/v1/media/receiver/play"
                        and response.request.method == "POST"
                    ),
                    timeout=15_000,
                ) as second_play_info:
                    play_button.click()
                second_play_response = second_play_info.value
                if second_play_response.status != 200:
                    raise SystemExit(
                        f"Post-expiry receiver play returned HTTP {second_play_response.status}: "
                        f"{_safe_response_text(second_play_response)!r}"
                    )
                second_play = second_play_response.json()
                if (
                    second_play.get("session_id") == first_play.get("session_id")
                    or int(second_play.get("generation", 0)) <= int(first_play.get("generation", 0))
                ):
                    raise SystemExit("Post-expiry play did not create a fresh session/generation.")
                _wait_confirmed(page, "playing")
                stopped = _click_receiver_control(page, "Stop Kodi")
                if not isinstance(stopped, dict) or (
                    stopped.get("state") != "stopped"
                    or stopped.get("active") is not False
                    or stopped.get("confirmed") is not True
                ):
                    raise SystemExit(f"Stop snapshot mismatch: {stopped!r}")
                _wait_visible_text(page, "Confirmed receiver state: stopped.")
                if page.get_by_role("button", name="Stop Kodi", exact=True).is_enabled():
                    raise SystemExit("Stop Kodi remained enabled after confirmed stop.")
                print(
                    "Advanced test clock past TTL; fresh explicit UI play acquired a new "
                    "session/generation and stopped with confirmed feedback."
                )

                expected_effects = [
                    "Player.Open", "Player.PlayPause", "Player.PlayPause", "Player.Seek",
                    "Player.Open", "Player.Stop",
                ]
                actual_effects = backend.effect_calls()
                if actual_effects != expected_effects:
                    raise SystemExit(
                        f"Final Kodi effect sequence mismatch: expected={expected_effects} "
                        f"actual={actual_effects}"
                    )

                # Verify exact UI-originated receiver traffic and no client secrets.
                play_requests = [
                    request for request in receiver_store["requests"]
                    if request["path"] == "/api/v1/media/receiver/play"
                ]
                if len(play_requests) != 3 or any(
                    request["body"] != {"offer_id": offer.offer_id}
                    for request in play_requests
                ):
                    raise SystemExit(f"Unexpected receiver play requests: {play_requests!r}")
                play_responses = [
                    response for response in receiver_store["responses"]
                    if response["method"] == "POST"
                    and response["path"] == "/api/v1/media/receiver/play"
                ]
                play_statuses = [response["status"] for response in play_responses]
                if play_statuses != [200, 409, 200]:
                    raise SystemExit(
                        f"UI play response statuses were not [200, 409, 200]: {play_statuses!r}"
                    )
                control_requests = [
                    request for request in receiver_store["requests"]
                    if request["path"] == "/api/v1/media/receiver/control"
                    and request["method"] == "POST"
                    and isinstance(request["body"], dict)
                    and request["body"].get("action") != "heartbeat"
                ]
                actions = [
                    request["body"].get("action") for request in control_requests
                ]
                expected_actions = [
                    "pause", "resume", "seek", "observe", "observe", "pause", "stop",
                ]
                if actions != expected_actions:
                    raise SystemExit(
                        f"UI receiver control action sequence mismatch: expected={expected_actions} "
                        f"actual={actions}"
                    )
                for request in control_requests[:6]:
                    body = request["body"]
                    if (
                        body.get("session_id") != first_handle["session_id"]
                        or body.get("generation") != first_handle["generation"]
                    ):
                        raise SystemExit(f"First-session control sent wrong handle: {body!r}")
                seek_body = control_requests[2]["body"]
                if set(seek_body) != {"session_id", "generation", "action", "position_seconds"} or seek_body.get("position_seconds") != 42:
                    raise SystemExit(f"UI seek body was not exact: {seek_body!r}")
                stop_body = control_requests[6]["body"]
                if (
                    stop_body.get("session_id") != second_play["session_id"]
                    or stop_body.get("generation") != second_play["generation"]
                ):
                    raise SystemExit(f"Post-expiry stop sent wrong handle: {stop_body!r}")
                for request in receiver_store["requests"]:
                    body = request.get("body")
                    if isinstance(body, dict) and (
                        "lease_token" in body or "ticket" in body or "owner_id" in body
                    ):
                        raise SystemExit(f"Client receiver request included a secret/override field: {body!r}")
                for response in receiver_store["responses"]:
                    text = response["text"]
                    if any(marker in text for marker in FORBIDDEN_CLIENT_SECRET_MARKERS) or ticket in text:
                        raise SystemExit(
                            f"Receiver response {response['method']} {response['path']} "
                            f"(HTTP {response['status']}) exposed a client secret marker."
                        )
                leaked = page.evaluate(
                    """secret => {
                      const blobs = [location.href, document.documentElement.innerHTML];
                      for (const storage of [localStorage, sessionStorage]) {
                        try {
                          for (let i = 0; i < storage.length; i += 1) {
                            const key = storage.key(i);
                            blobs.push(key, storage.getItem(key));
                          }
                        } catch (error) {}
                      }
                      return blobs.some(value => typeof value === 'string' && value.includes(secret));
                    }""",
                    ticket,
                )
                if leaked:
                    raise SystemExit("Receiver content ticket appeared in page DOM, URL, or storage.")
                if observations["open_requests"] or observations["open_sessions"]:
                    raise SystemExit("Receiver UI unexpectedly opened a browser playback lease.")
                if observations["page_errors"]:
                    raise SystemExit(f"Receiver UI recorded page errors: {observations['page_errors']!r}")

                print(
                    f"UI receiver control actions: {actions}; heartbeat requests="
                    f"{sum(1 for r in receiver_store['requests'] if isinstance(r.get('body'), dict) and r['body'].get('action') == 'heartbeat')}."
                )
                print(
                    f"UI receiver play response statuses: {play_statuses} "
                    "(initial play, unexpired conflict, post-expiry play)."
                )
                print(
                    f"Final fake Kodi effect sequence (exact): {actual_effects}; "
                    f"total RPC calls={len(backend.calls_copy())}."
                )
                print(
                    f"Receiver responses checked={len(receiver_store['responses'])}: no lease_token, "
                    "Cookie, content ticket, or client secret markers; DOM/storage clean; "
                    "browser playback opens=0."
                )
                print(
                    "PASS: real build_app managed receiver panel qualified through Playwright "
                    "with loopback fake Kodi RPC."
                )
                context.close()
                browser.close()
                browser = None
    finally:
        if browser is not None:
            try:
                browser.close()
            except Exception:
                pass
        if listener is not None and server is not None and server_thread is not None:
            try:
                qmi.stop_controller(listener, server, server_thread)
            except Exception:
                pass
        if fake_server is not None:
            try:
                fake_server.shutdown()
                fake_server.server_close()
            except Exception:
                pass
        if fake_thread is not None:
            fake_thread.join(timeout=2)
        for name, value in previous_env.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value


if __name__ == "__main__":
    _main()
