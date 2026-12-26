#!/usr/bin/env python3
"""Qualify local media-intent playback against the real controller on loopback.

The run uses only temporary, synthetic state: an FFmpeg-generated H.264/AAC MP4
registered through the production ``ozma-local`` library scanner, a temporary
SQLite media index, a temporary named viewer, and the real authenticated
controller API. Chromium signs in through the real UI login form, opens the
controller media page, requires the exact ``/ui/media-intent.wasm`` module to be
fetched, instantiated and dispatched through its compiled exports (eager or
lazy on playback start), and uses only visible transport controls for pause,
play, and seek while it persists progress and emits the temporary playback-owner
lease protocol. No bearer credential is injected into browser requests.

It also qualifies a second synthetic multi-audio/subtitle clip through the
visible HLS track selectors and playback controls, validates the lease binding to
that HLS offer/session/encoder, and after a controller restart signs in again to
resume the saved direct fixture from Continue Watching via the visible Resume and
Start playback controls at the saved position before revocation.

The test also checks conflict, cross-principal, unauthenticated, stale-token,
restart, and revoked-grant denials where applicable. It never contacts a live
provider, never opens external URLs, and never changes host audio settings
(Chromium is muted and no virtual audio device is created). The browser
playback lease secret is never printed or persisted by this script.
Set OZMA_MEDIA_EVIDENCE_DIR to save synthetic UI screenshots and step timings.
"""

from __future__ import annotations

from http.cookies import SimpleCookie
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[1]


def _ensure_playwright():
    """Import Playwright, re-execing under a Python that has it if necessary."""
    try:
        from playwright.sync_api import sync_playwright  # noqa: PLC0415
        return sync_playwright
    except ImportError:
        pass
    if os.environ.get("OZMA_QUALIFY_REEXEC") != "1":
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
                os.environ["OZMA_QUALIFY_REEXEC"] = "1"
                os.execv(candidate, [candidate, str(Path(__file__).resolve()), *sys.argv[1:]])
    raise SystemExit(
        "Python Playwright (with a cached Chromium browser) is required to run this qualification."
    )


# Import Playwright before inserting repository paths so a missing module can be
# diagnosed without partially importing controller code in the wrong process.
sync_playwright = _ensure_playwright()

sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "controller"))

from api import build_app  # noqa: E402
import api as controller_api  # noqa: E402
from auth import AuthConfig, create_jwt, verify_jwt  # noqa: E402
from media_library import register_local_library  # noqa: E402
from media_index import MediaIndex  # noqa: E402
from scenarios import ScenarioManager  # noqa: E402
from state import AppState  # noqa: E402
from transport import IdentityKeyPair  # noqa: E402
from users import UserManager  # noqa: E402
import uvicorn  # noqa: E402

FIXTURE_TITLE = "Media Intent Fixture"
HLS_FIXTURE_TITLE = "Media Intent HLS Fixture"
USERNAME = "qualification"
PASSWORD = "qualification-password"
OTHER_USERNAME = "other-viewer"
OTHER_PASSWORD = "other-password"
PRINCIPAL_SCOPE = "qualification:chromium-viewer"
PLAYBACK_OWNER_FALLBACK = "qualification-browser"
DIRECT_RENEWAL_TICKET_TTL_SECONDS = 3

WASM_INIT_SCRIPT = r"""
(() => {
  const obs = {
    instantiateCalls: 0,
    streamingCalls: 0,
    successfulInstantiations: 0,
    dispatchCalls: [],
    stateCalls: 0,
    resetCalls: 0,
    admissionBufferCalls: 0,
    lastAdmissionOffset: null,
    admissionCalls: [],
    errors: [],
  };
  window.__ozmaQualifyWasm = obs;
  function instrumentInstance(instance) {
    if (!instance || !instance.exports) return instance;
    const original = instance.exports;
    const wrapped = {};
    for (const key of Object.keys(original)) {
      const value = original[key];
      if (typeof value !== 'function') {
        wrapped[key] = value;
      } else if (key === 'dispatch') {
        wrapped[key] = function (...args) {
          const result = value(...args);
          obs.dispatchCalls.push({
            op: Number(args[0]),
            generation: Number(args[1]),
            sequence: Number(args[2]),
            result: Number(result),
          });
          return result;
        };
      } else if (key === 'state') {
        wrapped[key] = function (...args) {
          obs.stateCalls += 1;
          return value(...args);
        };
      } else if (key === 'reset') {
        wrapped[key] = function (...args) {
          obs.resetCalls += 1;
          return value(...args);
        };
      } else if (key === 'admission_buffer') {
        wrapped[key] = function (...args) {
          const offset = value(...args);
          obs.admissionBufferCalls += 1;
          obs.lastAdmissionOffset = Number(offset);
          return offset;
        };
      } else if (key === 'admit_playback_json') {
        wrapped[key] = function (...args) {
          const length = Number(args[0] || 0);
          let payload = null;
          try {
            const memory = original.memory;
            const offset = Number(obs.lastAdmissionOffset);
            if (
              memory && memory.buffer instanceof ArrayBuffer
              && Number.isInteger(length) && length > 0 && length <= 4096
              && Number.isInteger(offset) && offset >= 0
              && offset + length <= memory.buffer.byteLength
            ) {
              const bytes = new Uint8Array(memory.buffer, offset, length);
              payload = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
            }
          } catch (error) {
            obs.errors.push(String(error));
          }
          const result = Number(value(...args));
          obs.admissionCalls.push({ length, result, payload });
          return result;
        };
      } else {
        wrapped[key] = value;
      }
    }
    return { exports: wrapped };
  }
  function instrumentResult(result, fromStreaming) {
    try {
      if (result && result.instance && result.instance.exports) {
        obs.successfulInstantiations += 1;
        return { module: result.module, instance: instrumentInstance(result.instance) };
      }
      if (!fromStreaming && result && result.exports) {
        obs.successfulInstantiations += 1;
        return instrumentInstance(result);
      }
      if (fromStreaming && result && result.exports) {
        obs.successfulInstantiations += 1;
        return instrumentInstance(result);
      }
    } catch (error) {
      obs.errors.push(String(error));
    }
    return result;
  }
  const originalInstantiate = WebAssembly.instantiate.bind(WebAssembly);
  const originalStreaming = typeof WebAssembly.instantiateStreaming === 'function'
    ? WebAssembly.instantiateStreaming.bind(WebAssembly)
    : null;
  WebAssembly.instantiate = function (...args) {
    obs.instantiateCalls += 1;
    try {
      const result = originalInstantiate(...args);
      if (result && typeof result.then === 'function') {
        return result.then(
          resolved => instrumentResult(resolved, false),
          error => { obs.errors.push(String(error)); throw error; },
        );
      }
      return instrumentResult(result, false);
    } catch (error) {
      obs.errors.push(String(error));
      throw error;
    }
  };
  if (originalStreaming) {
    WebAssembly.instantiateStreaming = function (...args) {
      obs.streamingCalls += 1;
      try {
        const result = originalStreaming(...args);
        if (result && typeof result.then === 'function') {
          return result.then(
            resolved => instrumentResult(resolved, true),
            error => { obs.errors.push(String(error)); throw error; },
          );
        }
        return instrumentResult(result, true);
      } catch (error) {
        obs.errors.push(String(error));
        throw error;
      }
    };
  }
})();
"""


def api_request(
    origin: str, method: str, path: str, *, token: str | None = None,
    body: object | None = None, timeout: float = 20.0,
) -> tuple[int, dict[str, str], object]:
    """Perform one authenticated loopback API request without logging secrets."""
    headers: dict[str, str] = {}
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(origin + path, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read()
            status = response.status
            response_headers = {key.lower(): value for key, value in response.headers.items()}
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = exc.code
        response_headers = {key.lower(): value for key, value in exc.headers.items()}
    except Exception as exc:  # Network/loopback failure; omit any request headers.
        return 0, {}, {"error": str(exc)}
    try:
        parsed: object = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        parsed = raw.decode("utf-8", errors="replace")
    return status, response_headers, parsed


def login_token(origin: str, username: str, password: str) -> str:
    status, _headers, payload = api_request(
        origin, "POST", "/api/v1/auth/token",
        body={"username": username, "password": password},
    )
    token = payload.get("token") if isinstance(payload, dict) else None
    if status != 200 or not isinstance(token, str) or not token:
        raise SystemExit(f"Authenticated viewer login failed with HTTP {status}.")
    return token


class _DisposableControllerLifespan:
    """Manage only the disposable server's async HLS job queue lifecycle."""

    def __init__(self, controller_app):
        self._app = controller_app

    async def __call__(self, scope, receive, send):
        if scope["type"] != "lifespan":
            await self._app(scope, receive, send)
            return
        while True:
            message = await receive()
            if message["type"] == "lifespan.startup":
                jobs = getattr(self._app.state, "media_hls_jobs", None)
                if jobs is not None:
                    try:
                        await jobs.start()
                    except Exception as exc:
                        await send({
                            "type": "lifespan.startup.failed",
                            "message": f"HLS preparation jobs could not start: {type(exc).__name__}",
                        })
                        return
                await send({"type": "lifespan.startup.complete"})
            elif message["type"] == "lifespan.shutdown":
                jobs = getattr(self._app.state, "media_hls_jobs", None)
                if jobs is not None:
                    try:
                        await jobs.shutdown()
                    except Exception:
                        pass
                await send({"type": "lifespan.shutdown.complete"})
                return


def start_controller(controller_app):
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen(128)
    port = listener.getsockname()[1]
    server = uvicorn.Server(uvicorn.Config(
        _DisposableControllerLifespan(controller_app),
        log_level="error", lifespan="on",
    ))
    thread = threading.Thread(
        target=lambda: server.run(sockets=[listener]), daemon=True,
    )
    thread.start()
    deadline = time.monotonic() + 15
    while not server.started and time.monotonic() < deadline:
        time.sleep(0.05)
    if not server.started:
        listener.close()
        raise SystemExit("The controller did not start within 15 seconds.")
    return listener, server, thread, port


def stop_controller(listener, server, thread) -> None:
    server.should_exit = True
    thread.join(timeout=10)
    listener.close()


def build_controller_app(
    work: Path, index: MediaIndex, users: UserManager, keypair: IdentityKeyPair,
    viewer_id: str, *, media_ticket_keypair: IdentityKeyPair,
):
    state = AppState()
    app = build_app(
        state, ScenarioManager(work / "scenarios.json", state),
        auth_config=AuthConfig(enabled=True), user_manager=users, jwt_keypair=keypair,
        media_ticket_keypair=media_ticket_keypair,
    )
    app.state.media_catalog_runtime = (index, None, PRINCIPAL_SCOPE, viewer_id)
    app.state.media_index = index
    return app


def wait_for_observed_state(
    page, origin: str, token: str, session_id: str, predicate, *,
    timeout: float = 8.0, description: str = "playback observation",
) -> dict:
    deadline = time.monotonic() + timeout
    last: dict | None = None
    query = urllib.parse.quote(session_id, safe="")
    while time.monotonic() < deadline:
        status, _headers, payload = api_request(
            origin, "GET", f"/api/v1/media/playback?session_id={query}", token=token,
        )
        if status == 200 and isinstance(payload, dict):
            if "lease_token" in payload:
                raise SystemExit("GET /api/v1/media/playback exposed a lease token.")
            last = payload
            if predicate(payload):
                return payload
        page.wait_for_timeout(100)
    safe_last = None
    if last is not None:
        safe_last = {
            key: last.get(key)
            for key in ("session_id", "state", "generation", "sequence", "position_ms", "active", "expired")
        }
    raise SystemExit(
        f"Controller did not observe expected {description}; last={safe_last}"
    )


def video_state(page) -> dict | None:
    if page.locator("video").count() == 0:
        return None
    return page.locator("video").first.evaluate(
        """video => ({
          currentTime: video.currentTime,
          duration: video.duration,
          paused: video.paused,
          ended: video.ended,
          readyState: video.readyState,
          networkState: video.networkState,
          videoWidth: video.videoWidth,
          videoHeight: video.videoHeight,
          error: video.error ? video.error.code : null
        })"""
    )


def visible_locator(page, selectors: list[str]):
    for selector in selectors:
        locator = page.locator(selector)
        try:
            count = locator.count()
        except Exception:
            continue
        for index in range(min(count, 4)):
            candidate = locator.nth(index)
            try:
                if candidate.is_visible() and candidate.is_enabled():
                    return candidate
            except Exception:
                continue
    return None


def find_button(page, pattern: str):
    locator = page.get_by_role("button", name=re.compile(pattern, re.I))
    try:
        count = locator.count()
    except Exception:
        return None
    for index in range(count):
        candidate = locator.nth(index)
        try:
            if candidate.is_visible() and candidate.is_enabled():
                return candidate
        except Exception:
            continue
    return None


def wait_button(page, pattern: str, *, timeout: float = 10.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        button = find_button(page, pattern)
        if button is not None:
            return button
        page.wait_for_timeout(100)
    raise SystemExit(
        f"Visible enabled button matching {pattern!r} did not appear within {timeout:.0f} seconds."
    )


def wait_select_options(page, label: str, *, minimum: int, timeout: float = 10.0):
    select = page.get_by_label(label)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if select.count() > 0:
            candidate = select.first
            try:
                if candidate.is_visible() and candidate.is_enabled():
                    options = candidate.locator("option")
                    if options.count() >= minimum:
                        return candidate, options
            except Exception:
                pass
        page.wait_for_timeout(100)
    raise SystemExit(
        f"Visible select {label!r} did not expose at least {minimum} option(s) within "
        f"{timeout:.0f} seconds."
    )


TRANSPORT_SECTION = 'section[aria-labelledby="media-playback-owner-heading"]'


def wait_transport_button(page, name: str, *, timeout: float = 10.0):
    section = page.locator(TRANSPORT_SECTION)
    if section.count() == 0:
        raise SystemExit(
            "Media page did not expose the visible Playback owner transport controls."
        )
    button = section.get_by_role("button", name=name, exact=True)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if button.count() > 0:
            candidate = button.first
            try:
                if candidate.is_visible() and candidate.is_enabled():
                    return candidate
            except Exception:
                pass
        page.wait_for_timeout(100)
    raise SystemExit(
        f"Visible transport control {name!r} did not become enabled within {timeout:.0f} seconds."
    )


def click_transport_button(page, name: str, *, timeout: float = 10.0) -> None:
    wait_transport_button(page, name, timeout=timeout).click()


def set_visible_seek_control(page, target_seconds: float, *, timeout: float = 10.0) -> None:
    section = page.locator(TRANSPORT_SECTION)
    if section.count() == 0:
        raise SystemExit(
            "Media page did not expose the visible Playback owner transport controls."
        )
    range_input = section.get_by_label("Seek position", exact=True)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if range_input.count() > 0:
            candidate = range_input.first
            try:
                if candidate.is_visible() and candidate.is_enabled():
                    break
            except Exception:
                pass
        page.wait_for_timeout(100)
    else:
        raise SystemExit("Visible Seek position control did not become enabled in time.")
    candidate = range_input.first
    candidate.evaluate(
        """(input, value) => {
          const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
          setter.call(input, String(value));
          input.dispatchEvent(new Event('input', { bubbles: true }));
          input.dispatchEvent(new Event('change', { bubbles: true }));
        }""",
        target_seconds,
    )
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            current_value = float(candidate.input_value())
        except Exception:
            current_value = -1.0
        if abs(current_value - target_seconds) <= 0.25:
            break
        page.wait_for_timeout(50)
    else:
        raise SystemExit(
            "Visible Seek position control did not accept the requested seek position."
        )


def wait_for_compiled_intent_core(page, observations: dict, *, timeout: float = 15.0) -> None:
    target_path = "/ui/media-intent.wasm"
    deadline = time.monotonic() + timeout
    exact_responses = []
    core = None
    while time.monotonic() < deadline:
        exact_responses = [
            item for item in observations["wasm"]
            if item.get("path") == target_path and item.get("status") == 200
        ]
        core = page.evaluate("() => window.__ozmaQualifyWasm || null")
        if (
            exact_responses
            and isinstance(core, dict)
            and int(core.get("successfulInstantiations", 0)) >= 1
            and len(core.get("dispatchCalls", [])) >= 1
        ):
            break
        page.wait_for_timeout(100)
    if not exact_responses:
        raise SystemExit(
            f"Media page did not load the exact compiled module {target_path} with HTTP 200 "
            f"(observed .wasm responses: {observations['wasm']})."
        )
    loaded_wasm = exact_responses[-1]
    if not str(loaded_wasm.get("content_type", "")).lower().startswith(
        ("application/wasm", "application/octet-stream")
    ):
        raise SystemExit(
            f"Compiled module {target_path} had an unexpected content type: "
            f"{loaded_wasm.get('content_type')!r}."
        )
    if not isinstance(core, dict):
        raise SystemExit("WebAssembly instrumentation was not installed in the media page.")
    if int(core.get("successfulInstantiations", 0)) < 1:
        raise SystemExit(
            f"{target_path} was fetched but no WebAssembly module was successfully instantiated: "
            f"errors={core.get('errors')}"
        )
    dispatch_calls = core.get("dispatchCalls", [])
    accepted_dispatches = [
        call for call in dispatch_calls
        if isinstance(call, dict) and int(call.get("result", 0)) in {1, 2, 3}
    ]
    if not accepted_dispatches:
        raise SystemExit(
            f"{target_path} was instantiated but the compiled intent core accepted no dispatch: "
            f"calls={dispatch_calls}, errors={core.get('errors')}"
        )
    admission_calls = core.get("admissionCalls", [])
    admitted_admissions = [
        call for call in admission_calls
        if isinstance(call, dict) and int(call.get("result", 0)) == 1
    ]
    if int(core.get("admissionBufferCalls", 0)) < 1 or not admission_calls or not admitted_admissions:
        raise SystemExit(
            f"{target_path} did not execute real admission_buffer/admit_playback_json decisions: "
            f"buffer_calls={core.get('admissionBufferCalls')}, admissions={admission_calls}, "
            f"errors={core.get('errors')}"
        )
    expected_admission_fields = {
        "owner_id", "encoder_id", "destination_id", "session_id", "generation",
        "sequence", "feedback", "writer_count", "stop_reachable", "status_available",
        "operation", "state",
    }
    for call in admission_calls:
        payload_text = call.get("payload") if isinstance(call, dict) else None
        if not isinstance(payload_text, str):
            raise SystemExit(
                f"{target_path} admission call did not expose a readable JSON payload: {call}"
            )
        try:
            payload = json.loads(payload_text)
        except Exception as exc:
            raise SystemExit(
                f"{target_path} admission payload was not valid JSON: {payload_text!r} ({exc})"
            ) from exc
        if not isinstance(payload, dict) or set(payload) != expected_admission_fields:
            raise SystemExit(
                f"{target_path} admission payload did not have the exact flat schema: {payload}"
            )
        if (
            not isinstance(payload.get("status_available"), bool)
            or not isinstance(payload.get("stop_reachable"), bool)
            or not isinstance(payload.get("feedback"), bool)
        ):
            raise SystemExit(
                f"{target_path} admission payload had non-boolean live evidence: {payload}"
            )
    try:
        adapter_text = page.locator(TRANSPORT_SECTION).inner_text()
    except Exception:
        adapter_text = ""
    if not re.search(r"Core:\s*Rust WASM", adapter_text):
        raise SystemExit(
            "Playback owner did not report the observable Core: Rust WASM adapter state."
        )
    print(
        f"Verified exact {target_path} (HTTP 200, {loaded_wasm.get('content_type')}), "
        f"{core['successfulInstantiations']} real WebAssembly instantiation(s), "
        f"{len(dispatch_calls)} exported dispatch call(s) "
        f"({len(accepted_dispatches)} accepted), "
        f"{len(admission_calls)} real admission decision(s) "
        f"({len(admitted_admissions)} admitted), and visible Core: Rust WASM state."
    )


def fill_login_form(page, username: str, password: str) -> bool:
    password_input = visible_locator(page, [
        'input[type="password"]', 'input[autocomplete="current-password"]',
    ])
    if password_input is None:
        return False
    form = password_input.locator("xpath=ancestor::form[1]")
    username_input = None
    if form.count() > 0:
        candidates = form.locator(
            'input[type="text"], input[type="email"], input[autocomplete="username"], '
            'input[name*="user" i], input[id*="user" i]'
        )
        if candidates.count() > 0:
            username_input = candidates.first
    if username_input is None:
        username_input = visible_locator(page, [
            'input[autocomplete="username"]', 'input[name*="user" i]', 'input[type="text"]',
        ])
    if username_input is not None:
        try:
            username_input.fill(username)
        except Exception:
            pass
    password_input.fill(password)
    submit = None
    if form.count() > 0:
        buttons = form.get_by_role("button", name=re.compile(r"sign in|log in|login|continue|submit", re.I))
        if buttons.count() > 0:
            submit = buttons.first
    if submit is None:
        submit = find_button(page, r"^(Sign in|Log in|Login|Continue)$")
    if submit is not None:
        submit.click()
    else:
        password_input.press("Enter")
    page.wait_for_timeout(1200)
    return True


def create_observations() -> dict:
    return {
        "wasm": [],
        "api": [],
        "open_requests": [],
        "open_sessions": [],
        "event_requests": [],
        "browser_playback_gets": [],
        "progress_posts": [],
        "content_requests": [],
        "hls_sessions": [],
        "hls_jobs": [],
        "hls_requests": [],
        "page_errors": [],
    }


def attach_page_observers(page, observations: dict, lease_secret_holder: dict) -> None:
    def on_request(request):
        path = urllib.parse.urlsplit(request.url).path
        if path == "/api/v1/media/playback/open" and request.method == "POST":
            try:
                data = request.post_data_json
            except Exception:
                data = None
            if isinstance(data, dict):
                observations["open_requests"].append({
                    "offer_id": data.get("offer_id"),
                    "owner_id": data.get("owner_id"),
                    "encoder_id": data.get("encoder_id"),
                    "destination_id": data.get("destination_id"),
                })
        if path == "/api/v1/media/playback/event" and request.method == "POST":
            try:
                data = request.post_data_json
            except Exception:
                data = None
            if isinstance(data, dict):
                observations["event_requests"].append({
                    "event": data.get("event"),
                    "sequence": data.get("sequence"),
                    "position_ms": data.get("position_ms"),
                })
            else:
                observations["event_requests"].append({"event": None})

    def on_response(response):
        path = urllib.parse.urlsplit(response.url).path
        request = response.request
        if path.endswith(".wasm"):
            observations["wasm"].append({
                "path": path,
                "status": response.status,
                "content_type": response.headers.get("content-type", ""),
                "content_length": response.headers.get("content-length", ""),
            })
        if path == "/api/v1/auth/token" and request.method == "POST":
            # Record only the HTTP status: never read, retain, or log the token.
            observations["api"].append({
                "method": request.method, "path": path, "status": response.status,
            })
        if path.startswith("/api/v1/media/"):
            observations["api"].append({
                "method": request.method, "path": path, "status": response.status,
            })
        if (
            path.startswith("/api/v1/media/offers/") and path.endswith("/hls")
            and request.method == "POST"
        ):
            entry = {"status": response.status}
            if response.status in {200, 201, 202}:
                try:
                    payload = response.json()
                except Exception:
                    payload = {}
                if response.status in {200, 201}:
                    if isinstance(payload, dict):
                        for key in (
                            "session_id", "audio_stream_index", "audio_language",
                            "subtitle_stream_index", "subtitle_language", "subtitle_kind",
                        ):
                            entry[key] = payload.get(key)
                    observations["hls_sessions"].append(entry)
                elif isinstance(payload, dict):
                    observations["hls_jobs"].append({
                        "status": response.status,
                        "job_id": payload.get("job_id"),
                        "status_url": payload.get("status_url"),
                    })
            else:
                observations["hls_sessions"].append(entry)
        if path.startswith("/api/v1/media/hls-jobs/") and request.method == "GET":
            if response.status == 202:
                observations["hls_jobs"].append({"status": response.status, "path": path})
            else:
                entry = {"status": response.status}
                if response.status == 200:
                    try:
                        payload = response.json()
                    except Exception:
                        payload = {}
                    if isinstance(payload, dict):
                        for key in (
                            "session_id", "audio_stream_index", "audio_language",
                            "subtitle_stream_index", "subtitle_language", "subtitle_kind",
                        ):
                            entry[key] = payload.get(key)
                observations["hls_sessions"].append(entry)
        if path.startswith("/api/v1/media/hls/"):
            observations["hls_requests"].append({"path": path, "status": response.status})
        if path == "/api/v1/media/playback/open" and request.method == "POST":
            if response.status == 200:
                try:
                    open_payload = response.json()
                except Exception:
                    open_payload = {}
                if isinstance(open_payload, dict):
                    session_value = open_payload.get("session_id")
                    generation = open_payload.get("generation")
                    secret_value = open_payload.get("lease_token")
                    if isinstance(secret_value, str):
                        lease_secret_holder["value"] = secret_value
                    observations["open_sessions"].append({
                        "session_id": session_value,
                        "generation": generation,
                        "status": response.status,
                    })
                    open_payload.clear()
            else:
                observations["open_sessions"].append({
                    "session_id": None, "generation": None, "status": response.status,
                })
        if path == "/api/v1/media/playback" and request.method == "GET":
            if response.status == 200:
                try:
                    playback_payload = response.json()
                except Exception:
                    playback_payload = {}
                if isinstance(playback_payload, dict):
                    observations["browser_playback_gets"].append({
                        "session_id": playback_payload.get("session_id"),
                        "state": playback_payload.get("state"),
                        "position_ms": playback_payload.get("position_ms"),
                        "sequence": playback_payload.get("sequence"),
                        "has_lease_token": "lease_token" in playback_payload,
                    })
            else:
                observations["browser_playback_gets"].append({
                    "session_id": None, "state": None, "position_ms": None,
                    "sequence": None, "status": response.status,
                })
        if path == "/api/v1/media/progress" and request.method == "POST":
            try:
                progress_body = request.post_data_json
            except Exception:
                progress_body = None
            if isinstance(progress_body, dict):
                observations["progress_posts"].append({
                    "status": response.status,
                    "position_ms": progress_body.get("position_ms"),
                    "duration_ms": progress_body.get("duration_ms"),
                    "identity": "session_id" if progress_body.get("session_id") else (
                        "offer_id" if progress_body.get("offer_id") else None
                    ),
                })
            else:
                observations["progress_posts"].append({"status": response.status})
        if (
            path.startswith("/api/v1/media/offers/") and path.endswith("/content")
            and request.method == "GET"
        ):
            observations["content_requests"].append({
                "range": request.headers.get("range"),
                "status": response.status,
                "content_range": response.headers.get("content-range"),
            })

    page.on("request", on_request)
    page.on("response", on_response)
    page.on("pageerror", lambda error: observations["page_errors"].append(str(error)))


def open_ui_media_page(
    playwright, browser_candidates, origin: str, observations: dict,
    lease_secret_holder: dict, *, dedicated_media: bool, label: str = "viewer",
    username=USERNAME, password=PASSWORD, ui_only=False,
):
    browser = playwright.chromium.launch(
        executable_path=str(browser_candidates[-1]), headless=True,
        args=[
            "--no-sandbox", "--autoplay-policy=no-user-gesture-required",
            "--mute-audio",
        ],
    )
    context = browser.new_context(viewport={"width": 1280, "height": 900})
    page = context.new_page()
    page.set_default_timeout(15_000)
    if not ui_only:
        page.add_init_script(WASM_INIT_SCRIPT)

    def block_external(route):
        parsed = urllib.parse.urlsplit(route.request.url)
        if (
            parsed.scheme in {"http", "https"}
            and parsed.hostname not in {"127.0.0.1", "localhost"}
        ):
            # Never let the qualification page contact external hosts.
            route.abort()
            return
        route.continue_()

    page.route("**/*", block_external)
    if not ui_only:
        attach_page_observers(page, observations, lease_secret_holder)
    else:
        def count(request):
            if request.url == origin + '/api/v1/media/continue-watching':
                observations['reads'] += 1
            if request.url == origin + '/api/v1/media/playback/open':
                observations['opens'] += 1
        page.on('request', count)

    if dedicated_media:
        media_response = page.goto(origin + "/media", wait_until="domcontentloaded")
        if media_response is None or media_response.status >= 400:
            raise SystemExit(
                "Dedicated /media page did not load: "
                f"HTTP {media_response.status if media_response else 'none'}"
            )
        page.wait_for_timeout(500)
        if fill_login_form(page, username, password):
            page.wait_for_timeout(500)
        if urllib.parse.urlsplit(page.url).path.rstrip("/") != "/media":
            page.goto(origin + "/media", wait_until="domcontentloaded")
            page.wait_for_timeout(300)
    else:
        page.goto(origin + "/ui/login", wait_until="domcontentloaded")
        try:
            page.get_by_label("Username (optional)").fill(username)
        except Exception:
            username_field = visible_locator(page, [
                'input[autocomplete="username"]', 'input[type="text"]',
            ])
            if username_field is not None:
                username_field.fill(username)
        password_field = visible_locator(page, [
            'input[type="password"]', 'input[autocomplete="current-password"]',
        ])
        if password_field is None:
            raise SystemExit("Controller login page did not expose a password field.")
        password_field.fill(password)
        submit = find_button(page, r"^Sign in$")
        if submit is not None:
            submit.click()
        else:
            password_field.press("Enter")
        try:
            page.get_by_role("link", name="Media").first.click(timeout=10_000)
        except Exception:
            raise SystemExit(
                "Controller login succeeded but the visible Media navigation link was unavailable."
            )
        page.wait_for_url(re.compile(r"/ui/media(?:$|[/?#])"), timeout=10_000)
        page.wait_for_timeout(300)
        print(
            f"{label} signed in through the real UI login form and navigated to {page.url} "
            "without injecting any bearer credential."
        )
    return browser, context, page


def checkpoint(page, step: str, started: float, *, surface=None) -> None:
    elapsed = round((time.monotonic() - started) * 1000)
    print(f"Media journey: {step} {elapsed} ms")
    target = os.environ.get("OZMA_MEDIA_EVIDENCE_DIR")
    if not target:
        return
    directory = Path(target)
    directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    with (directory / "timings.jsonl").open("a", encoding="utf-8") as output:
        output.write(json.dumps({"step": step, "elapsed_ms": elapsed}) + "\n")
    if surface is not None:
        surface.screenshot(path=directory / f"{step}.png")
    else:
        page.screenshot(path=directory / f"{step}.png")


def qualify_catalog_continuations(page) -> None:
    """Exercise the SPA against isolated index pages without modifying the viewer's catalog."""
    from media_index import ProviderMediaItem, StaleCatalogCursor
    from playwright.sync_api import expect

    query = page.locator('#media-query')
    results = page.get_by_role('list', name='Catalog results').get_by_role('listitem')
    status = page.locator('main form + p[role="status"]').first
    browse = page.get_by_role('button', name='Browse catalog', exact=True)
    search = page.get_by_role('button', name='Search catalog', exact=True)
    more = page.get_by_role('button', name='Load more', exact=True)
    scope = 'paging-fixture'
    pattern = re.compile(r'/api/v1/media/catalog/(browse|search)\?')
    calls = []
    pending = []
    fail_next = False
    delay = True

    def episode(n, revision):
        return ProviderMediaItem('jellyfin', f'page-{n:03}', scope, f'Chapter {n:03}',
                                 'episode', revision, {})

    def respond(route):
        nonlocal fail_next
        url = urllib.parse.urlsplit(route.request.url)
        params = dict(urllib.parse.parse_qsl(url.query))
        term, cursor = params.get('q'), params.get('cursor')
        mode = url.path.rsplit('/', 1)[-1]
        calls.append((mode, term, bool(cursor)))
        if fail_next:
            fail_next = False
            return route.fulfill(status=503, json={'detail': 'Media catalog is not configured'})
        limit = int(params['limit'])
        try:
            if mode == 'search':
                result = index.search_page(scope, term, limit=limit, cursor=cursor)
            else:
                result = index.browse_page(scope, limit=limit, cursor=cursor)
        except StaleCatalogCursor as exc:
            return route.fulfill(status=409, json={'detail': str(exc)})
        payload = dict(items=list(result.items), next_cursor=result.next_cursor,
                       snapshot_revision=result.snapshot_revision, principal_scope=scope)
        if delay:
            pending.append((route, payload))
            return
        route.fulfill(json=payload)

    with tempfile.TemporaryDirectory() as directory:
        index = MediaIndex(Path(directory) / 'pages.sqlite')
        index.sync('jellyfin', scope, [episode(i, 'a') for i in range(1, 52)],
                   cursor=None, completed=True, full_scan=True)
        page.route(pattern, respond)
        try:
            query.fill('Chapter')
            with page.expect_request(pattern):
                search.click()
            query.fill('Extra')
            expect(search).to_be_disabled()
            delay = False
            route, payload = pending.pop()
            route.fulfill(json=payload)
            expect(results).to_have_count(50)
            expect(status).to_contain_text('Results for “Chapter”')
            fail_next = True
            browse.click()
            expect(status).to_contain_text('Media catalog is not configured')
            expect(results).to_have_count(0)
            expect(more).to_have_count(0)

            for mode, term, start in [('browse', None, browse), ('search', 'Chapter', search)]:
                query.fill(term or 'Extra')
                start.click()
                expect(results).to_have_count(50)
                query.fill('Extra')
                index.sync('jellyfin', scope, [episode(1, mode)], cursor=None, completed=True)
                more.click()
                restart = page.get_by_role('button', name=f'Catalog changed. Restart {mode}', exact=True)
                expect(restart).to_be_in_viewport()
                expect(more).to_have_count(0)
                expect(results).to_have_count(50)
                restart.click()
                expect(more).to_be_enabled()
                expect(query).to_have_value('Extra')
                assert calls[-1] == (mode, term, False)
                fail_next = True
                more.click()
                expect(status).to_contain_text('Media catalog is not configured')
                expect(results).to_have_count(50)
                more.click()
                expect(results).to_have_count(51)
                expect(results.last).to_contain_text('Chapter 051')
                expect(more).to_have_count(0)
                assert calls[-2:] == [(mode, term, True)] * 2
        finally:
            page.unroute(pattern, respond)


def qualify_search_recovery(page, observations: dict) -> None:
    desktop = page.viewport_size
    # Leave room for the controller's persistent sidebar beside a narrow main pane.
    page.set_viewport_size({"width": 640, "height": 844})
    query = page.get_by_label("Search media", exact=True)
    if query.evaluate("el => el.clientWidth < 150 || el.getBoundingClientRect().right > innerWidth"):
        raise SystemExit("Search field is unusable in the narrow media pane.")
    query.fill("No such synthetic title")
    started = time.monotonic()
    query.press("Enter")
    page.get_by_text("No matching catalog items.", exact=True).wait_for()
    checkpoint(page, "empty-search", started)
    # Fail one request in Chromium only. The retry must reach the real catalog.
    page.route("**/api/v1/media/catalog/search?*", lambda route: route.fulfill(
        status=503, json={"detail": "Fixture temporarily unavailable"},
    ), times=1)
    query.fill("Media Intent")
    started = time.monotonic()
    query.press("Enter")
    page.get_by_text(re.compile(r"Fixture temporarily unavailable.*Try Search catalog again")).wait_for()
    checkpoint(page, "search-failure", started)
    if query.input_value() != "Media Intent":
        raise SystemExit("Failed catalog search lost the query.")
    started = time.monotonic()
    page.get_by_role("button", name="Search catalog", exact=True).click()
    results = page.get_by_role("list", name="Catalog results")
    for title in (FIXTURE_TITLE, HLS_FIXTURE_TITLE):
        results.get_by_text(title, exact=True).wait_for()
    page.wait_for_function("document.activeElement?.getAttribute('aria-label') === 'Catalog results'")
    if not results.evaluate("el => el.firstElementChild.getBoundingClientRect().bottom <= innerHeight"):
        raise SystemExit("The first catalog result is below the viewport after search.")
    if observations["open_requests"]:
        raise SystemExit("Catalog search unexpectedly opened playback.")
    if not results.evaluate("el => el.getBoundingClientRect().right <= innerWidth && el.scrollWidth <= el.clientWidth"):
        raise SystemExit("Catalog results overflow the narrow media pane.")
    checkpoint(page, "search-recovery", started, surface=results)
    page.set_viewport_size(desktop)


def check_player_visible(page) -> None:
    page.wait_for_function("""() => {
      const rect = document.querySelector('video').getBoundingClientRect();
      return rect.top >= 0 && rect.bottom <= innerHeight && rect.width > 0;
    }""", timeout=3000)


def search_and_select_fixture(page, title: str, *, existing_results: bool = False) -> None:
    search_input = None
    search_deadline = time.monotonic() + 10
    while time.monotonic() < search_deadline:
        search_input = visible_locator(page, [
            'input[aria-label*="Search" i]',
            'input[placeholder*="Search" i]',
            'input[id*="search" i]',
            'input[name*="search" i]',
            'input[type="search"]',
        ])
        if search_input is not None:
            break
        page.wait_for_timeout(100)
    if search_input is not None and not existing_results:
        search_input.fill(title)
        search_button = find_button(page, r"^Search( catalog| media)?$")
        if search_button is not None:
            search_button.click()
        else:
            search_input.press("Enter")
    try:
        page.get_by_text(re.compile(re.escape(title), re.I)).first.wait_for(timeout=12_000)
    except Exception:
        body_text = page.locator("body").inner_text()[:500]
        raise SystemExit(
            f"Media page did not show the registered fixture {title!r} "
            f"at {page.url}: {body_text!r}"
        )
    results = page.get_by_role("list", name="Catalog results")
    row = results.get_by_role("listitem").filter(has=page.get_by_text(title, exact=True))
    started = time.monotonic()
    row.get_by_role("button", name="Play", exact=True).click()
    heading = page.get_by_role("heading", name=title, exact=True)
    heading.wait_for()
    page.wait_for_function("document.activeElement?.id === 'media-selection'")
    if not heading.evaluate("el => el.getBoundingClientRect().top >= 0 && el.getBoundingClientRect().bottom <= innerHeight"):
        raise SystemExit("Selected title was outside the viewport.")
    if existing_results:
        checkpoint(page, "direct-selection", started, surface=heading.locator(".."))
    fill_identity_inputs(page)


def wait_for_open_session(
    page, observations: dict, *, start_index: int = 0, timeout: float = 25.0,
) -> tuple[dict, dict]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        opens = observations["open_sessions"][start_index:]
        failed = [entry for entry in opens if entry.get("status") != 200]
        if failed:
            raise SystemExit(
                "Browser playback open was denied: "
                f"{[{k: v for k, v in entry.items()} for entry in failed]}"
            )
        successful = [
            entry for entry in opens
            if entry.get("status") == 200 and isinstance(entry.get("session_id"), str)
        ]
        if successful:
            if not observations["open_requests"]:
                raise SystemExit("Browser open request details were not observable.")
            return successful[-1], observations["open_requests"][-1]
        page.wait_for_timeout(100)
    raise SystemExit(
        "Browser did not POST /api/v1/media/playback/open while starting playback."
    )


def wait_playing_video(page, *, timeout: float = 20.0, width: int = 640, height: int = 360) -> dict:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        state = video_state(page)
        if (
            state is not None and state["readyState"] >= 2 and not state["paused"]
            and state["error"] is None
            and state["videoWidth"] == width and state["videoHeight"] == height
        ):
            return state
        page.wait_for_timeout(100)
    last = video_state(page)
    raise SystemExit(
        f"Browser video did not enter playing state at {width}x{height}: {last}"
    )


def wait_video_advance(page, from_seconds: float, *, delta: float = 0.8, timeout: float = 12.0) -> dict:
    page.wait_for_function(
        """args => {
          const video = document.querySelector('video');
          return video && !video.paused && video.currentTime >= args.from + args.delta;
        }""",
        arg={"from": from_seconds, "delta": delta}, timeout=int(timeout * 1000),
    )
    return video_state(page)


def fill_identity_inputs(page) -> None:
    for label_pattern, value in (
        (r"^owner(_id)?$|player name|owner id|owner", "qualification-browser"),
        (r"^encoder(_id)?$|encoder id", "chromium-encoder"),
        (r"^destination(_id)?$|destination id", "browser-destination"),
    ):
        locator = page.get_by_label(re.compile(label_pattern, re.I))
        try:
            count = locator.count()
        except Exception:
            continue
        for index in range(min(count, 2)):
            field = locator.nth(index)
            try:
                if field.is_visible() and field.is_editable() and not field.input_value().strip():
                    field.fill(value)
            except Exception:
                continue


def validate_lease_binding(
    page, origin: str, viewer_token: str, session_id: str, open_request: dict,
    *, expected_state: str, min_position_ms: int | None = None, timeout: float = 20.0,
) -> dict:
    def matches(body: dict) -> bool:
        if body.get("session_id") != session_id:
            return False
        for field in ("offer_id", "owner_id", "encoder_id", "destination_id"):
            if body.get(field) != open_request.get(field):
                return False
        if body.get("state") != expected_state:
            return False
        if min_position_ms is not None and int(body.get("position_ms", 0)) < min_position_ms:
            return False
        return True

    return wait_for_observed_state(
        page, origin, viewer_token, session_id, matches, timeout=timeout,
        description=f"lease binding and observed {expected_state} state",
    )


def assert_lease_secret_not_exposed(page, lease_secret_holder: dict) -> None:
    lease_secret = lease_secret_holder.get("value")
    if not lease_secret:
        return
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
        lease_secret,
    )
    lease_secret_holder["value"] = None
    if leaked:
        raise SystemExit(
            "Playback lease secret was exposed in page DOM, URL, or browser storage."
        )


def qualify_hls_fixture(
    playwright, browser_candidates, origin: str, viewer_token: str, hls_offer,
    index: MediaIndex, *, dedicated_media: bool,
) -> dict:
    observations = create_observations()
    lease_secret_holder: dict[str, str | None] = {"value": None}
    browser, context, page = open_ui_media_page(
        playwright, browser_candidates, origin, observations, lease_secret_holder,
        dedicated_media=dedicated_media, label="HLS viewer",
    )
    try:
        search_and_select_fixture(page, HLS_FIXTURE_TITLE)
        audio_select, audio_options = wait_select_options(page, "Audio track", minimum=2)
        audio_choices = audio_options.evaluate_all(
            "opts => opts.map(o => ({value: o.value, text: (o.textContent || '').trim(), disabled: o.disabled}))"
        )
        default_audio = audio_select.input_value()
        alternate_audio = next(
            (choice for choice in audio_choices
             if choice["value"] and choice["value"] != default_audio and not choice["disabled"]),
            None,
        )
        if alternate_audio is None:
            raise SystemExit("Media page did not expose an alternate audio track choice.")
        subtitle_select, subtitle_options = wait_select_options(
            page, "Subtitles (burned into video)", minimum=2,
        )
        subtitle_choices = subtitle_options.evaluate_all(
            "opts => opts.map(o => ({value: o.value, text: (o.textContent || '').trim(), disabled: o.disabled}))"
        )
        chosen_subtitle = next(
            (choice for choice in subtitle_choices if choice["value"] and not choice["disabled"]),
            None,
        )
        if chosen_subtitle is None:
            raise SystemExit("Media page did not expose an enabled subtitle choice.")
        tracks_started = time.monotonic()
        audio_select.select_option(value=alternate_audio["value"])
        subtitle_select.select_option(value=chosen_subtitle["value"])
        if (
            audio_select.input_value() != alternate_audio["value"]
            or subtitle_select.input_value() != chosen_subtitle["value"]
        ):
            raise SystemExit("Visible HLS track selectors did not retain the chosen options.")
        checkpoint(page, "hls-tracks", tracks_started, surface=page.locator("#media-selection").locator(".."))
        started = time.monotonic()
        wait_button(page, r"^Start playback$", timeout=10).click()

        deadline = time.monotonic() + 120
        while time.monotonic() < deadline and not observations["hls_sessions"]:
            if observations["page_errors"]:
                raise SystemExit(
                    f"Media page raised browser errors during HLS packaging: {observations['page_errors']}"
                )
            page.wait_for_timeout(200)
        if not observations["hls_sessions"]:
            raise SystemExit("HLS packaging did not complete within 120 seconds.")
        hls_session = observations["hls_sessions"][-1]
        if hls_session.get("status") not in {200, 201}:
            raise SystemExit(
                f"Browser HLS session start failed with HTTP {hls_session.get('status')}."
            )
        hls_session_id = hls_session.get("session_id")
        chosen_audio_index = int(alternate_audio["value"])
        chosen_subtitle_index = int(chosen_subtitle["value"])
        if (
            not isinstance(hls_session_id, str)
            or hls_session.get("audio_stream_index") != chosen_audio_index
            or hls_session.get("subtitle_stream_index") != chosen_subtitle_index
        ):
            raise SystemExit(
                "HLS session did not retain the alternate audio/subtitle choice: "
                f"chosen_audio={chosen_audio_index}, chosen_subtitle={chosen_subtitle_index}, "
                f"response={hls_session}"
            )
        stored_session = index.get_hls_session(hls_session_id, PRINCIPAL_SCOPE)
        if (
            stored_session is None
            or stored_session.audio_stream_index != chosen_audio_index
            or stored_session.subtitle_stream_index != chosen_subtitle_index
        ):
            raise SystemExit("Durable HLS session did not persist the chosen tracks.")

        open_entry, open_request = wait_for_open_session(page, observations, timeout=30)
        lease_session_id = open_entry["session_id"]
        if (
            open_request.get("offer_id") != hls_offer.offer_id
            or open_request.get("encoder_id") != hls_session_id
            or open_request.get("destination_id") != "default"
        ):
            raise SystemExit(
                "HLS playback lease did not bind the HLS offer/session/encoder: "
                f"open_request={open_request}, hls_session={hls_session_id}"
            )
        playing_state = wait_playing_video(page, timeout=30)
        check_player_visible(page)
        checkpoint(page, "hls-playing", started, surface=page.locator("video"))
        start_seconds = playing_state["currentTime"]
        advanced_state = wait_video_advance(page, start_seconds, delta=0.8, timeout=15)
        checkpoint(page, "hls-caption", started, surface=page.locator("video"))
        if advanced_state["currentTime"] <= start_seconds + 0.6:
            raise SystemExit("HLS playback did not advance.")
        observed = validate_lease_binding(
            page, origin, viewer_token, lease_session_id, open_request,
            expected_state="playing", timeout=30,
        )
        hls_requests = [
            entry for entry in observations["hls_requests"]
            if f"/api/v1/media/hls/{hls_session_id}/" in entry["path"]
        ]
        if not any(
            entry["path"].endswith("/master.m3u8") and entry["status"] == 200
            for entry in hls_requests
        ) or not any(
            entry["status"] == 200
            and (entry["path"].endswith("/index.m3u8") or "/segment_" in entry["path"])
            for entry in hls_requests
        ):
            raise SystemExit(
                "HLS master/variant/segment delivery was not observed successfully: "
                f"{hls_requests[:8]}"
            )
        if observations["page_errors"]:
            raise SystemExit(f"Media page raised uncaught browser errors: {observations['page_errors']}")
        assert_lease_secret_not_exposed(page, lease_secret_holder)
        print(
            "HLS multi-audio/subtitle playback qualified: "
            f"audio={chosen_audio_index} ({alternate_audio['text']}), "
            f"subtitle={chosen_subtitle_index} ({chosen_subtitle['text']}), "
            f"session_id={hls_session_id}, lease encoder={open_request['encoder_id']}, "
            f"destination={open_request['destination_id']}, observed state={observed['state']}, "
            f"time advanced {start_seconds:.2f}s -> {advanced_state['currentTime']:.2f}s."
        )
        return {
            "session_id": hls_session_id, "lease_session_id": lease_session_id,
            "audio_stream_index": chosen_audio_index,
            "subtitle_stream_index": chosen_subtitle_index,
            "advanced_seconds": advanced_state["currentTime"],
        }
    finally:
        try:
            context.close()
        finally:
            browser.close()



def qualify_direct_recovery(
    playwright, browser_candidates, origin, viewer_token, offer, *, dedicated_media,
    progress_query, saved_ms,
) -> None:
    """Interrupt an active renewal, then simulate removed bytes on explicit retry."""
    obs = create_observations()
    secret = {"value": None}
    browser, context, page = open_ui_media_page(
        playwright, browser_candidates, origin, obs, secret,
        dedicated_media=dedicated_media, label="Recovery viewer",
    )
    base = f"{origin}/api/v1/media/offers/{urllib.parse.quote(offer.offer_id, safe='')}"
    tickets = 0
    reads = 0
    missing = False
    failures = []

    def ticket(route):
        nonlocal tickets
        tickets += 1
        if tickets == 2:
            route.abort("internetdisconnected")
        else:
            route.continue_()

    def content(route):
        nonlocal reads
        reads += 1
        if missing:
            route.fulfill(status=404, headers={"Cache-Control": "no-store"}, body="Unavailable")
        else:
            route.continue_()

    def progress():
        status, _, data = api_request(origin, "GET", f"/api/v1/media/progress?{progress_query}", token=viewer_token)
        if status != 200 or not data.get("progress"):
            raise SystemExit("Missing viewer progress during recovery.")
        return data["progress"]["position_ms"]

    def leases(expected):
        sessions = obs["open_sessions"]
        if len(obs["open_requests"]) != len(expected) or len(sessions) != len(expected):
            raise SystemExit("Unexpected number of leases during recovery.")
        if len({s["session_id"] for s in sessions}) != len(expected):
            raise SystemExit("Reused lease during recovery.")
        for session, state in zip(sessions, expected):
            query = urllib.parse.urlencode({"session_id": session["session_id"]})
            status, _, data = api_request(origin, "GET", f"/api/v1/media/playback?{query}", token=viewer_token)
            if session is not sessions[-1]:
                # The next open fences all earlier generations of this owner.
                if status != 409:
                    raise SystemExit(f"Earlier lease was not fenced: HTTP {status}.")
                continue
            if status != 200 or data.get("state") != state or data.get("active") != (state == "playing"):
                raise SystemExit(f"Unexpected recovery lease state: expected {state}, got {data.get('state')}.")

    def stopped(step, pattern, expected, started):
        error = page.get_by_text(re.compile(pattern, re.I)).first
        error.wait_for(timeout=8000)
        page.wait_for_function("""() => {
          const v = document.querySelector('video');
          return v.paused && !v.getAttribute('src') && v.readyState === 0;
        }""")
        before = (tickets, reads, len(obs["open_requests"]))
        page.wait_for_timeout(3500)  # Longer than the existing short ticket lifetime.
        if before != (tickets, reads, len(obs["open_requests"])):
            raise SystemExit("Automatic retry after playback failure.")
        leases(expected)
        assert_lease_secret_not_exposed(page, secret)
        visible = error.evaluate("el => el.getBoundingClientRect().top >= 0 && el.getBoundingClientRect().bottom <= innerHeight")
        actionable = "try Start playback again" in error.inner_text()
        position = progress()
        print(f"{step}: error in viewport={visible}, guidance={actionable}, progress={position}ms, "
              f"latest lease={expected[-1]}, prior fenced={len(expected)-1}, ticket requests={tickets}, "
              f"content reads={reads}, quiet=3500ms")
        checkpoint(page, step, started)
        if not visible or not actionable:
            failures.append(f"{step} needs a visible actionable error")
        if not page.get_by_role("button", name="Start playback", exact=True).evaluate(
            "el => !el.disabled && el.getBoundingClientRect().top >= 0 && el.getBoundingClientRect().bottom <= innerHeight"
        ):
            failures.append(f"{step} needs a visible retry control")
        return position

    try:
        page.route(base + "/content-ticket", ticket)
        page.route(base + "/content", content)
        search_and_select_fixture(page, FIXTURE_TITLE)
        started = time.monotonic()
        wait_button(page, r"^Start playback$").click()
        initial = wait_playing_video(page)
        wait_video_advance(page, initial["currentTime"], delta=0.5)
        if abs(initial["currentTime"] * 1000 - saved_ms) > 1000:
            raise SystemExit("Recovery scenario did not begin at the saved checkpoint.")
        interrupted = stopped("disconnected", "Playback stopped: .*ticket renewal", ["closed"], started)
        if tickets != 2 or interrupted < saved_ms + 500:
            raise SystemExit("Interruption did not retain newly played progress.")
        missing = True
        prior_reads = reads
        started = time.monotonic()
        wait_button(page, r"^Start playback$").click()
        retained = stopped("missing-content", "could not open|media is unavailable", ["closed", "failed"], started)
        if tickets != 3 or reads != prior_reads + 1 or retained != interrupted:
            raise SystemExit("Missing content retried or changed saved progress.")
        missing = False
        started = time.monotonic()
        wait_button(page, r"^Start playback$").click()
        recovered = wait_playing_video(page)
        wait_video_advance(page, recovered["currentTime"], delta=0.5)
        leases(["closed", "failed", "playing"])
        checkpoint(page, "restored", started, surface=page.locator("video"))
        print(f"Restored at {recovered['currentTime']:.3f}s, saved={retained}ms, leases=fenced/fenced/playing")
        if abs(recovered["currentTime"] * 1000 - retained) > 700:
            failures.append("explicit retry lost the interruption checkpoint")
        if tickets != 4 or obs["page_errors"] or page.locator("video").count() != 1:
            raise SystemExit("Unexpected ticket requests, duplicate players or page errors.")
        if page.get_by_text(re.compile("try Start playback again")).count():
            raise SystemExit("Recovery left stale error guidance on screen.")
        assert_lease_secret_not_exposed(page, secret)
        wait_button(page, r"^Stop playback$|^Stop$").click()
        page.wait_for_timeout(3500)
        leases(["closed", "failed", "closed"])
        if tickets != 4 or sum(e["event"] == "playing" for e in obs["event_requests"]) != 2:
            raise SystemExit("Unexpected automatic renewal or duplicate playing event.")
        if failures:
            raise SystemExit("; ".join(failures))
        print("PASS: direct interruption, missing content, explicit resume and final release.")
    finally:
        context.close()
        browser.close()


def qualify_direct_ticket_renewal(
    playwright, browser_candidates, origin: str, viewer_token: str, offer,
    *, dedicated_media: bool, media_public_key: bytes, controller_public_key: bytes,
) -> dict:
    """Exercise real browser direct-ticket renewal with a short test-only TTL.

    The controller's content-ticket lifetime is temporarily shortened by the
    caller for this isolated browser scenario.  A browser route injects one
    terminal rejection only for the renewal under test; no production timeout
    or controller behavior is changed.
    """
    observations = create_observations()
    lease_secret_holder: dict[str, str | None] = {"value": None}
    browser, context, page = open_ui_media_page(
        playwright, browser_candidates, origin, observations, lease_secret_holder,
        dedicated_media=dedicated_media, label="Ticket renewal viewer",
    )
    expected_ticket_path = (
        f"/api/v1/media/offers/{urllib.parse.quote(offer.offer_id, safe='')}/content-ticket"
    )
    expected_content_path = (
        f"/api/v1/media/offers/{urllib.parse.quote(offer.offer_id, safe='')}/content"
    )
    route_state = {
        "reject_renewals": False,
        "posts": [],
        "responses": [],
    }

    def ticket_route(route):
        request = route.request
        if request.method != "POST":
            route.continue_()
            return
        path = urllib.parse.urlsplit(request.url).path
        if path != expected_ticket_path:
            route.continue_()
            return
        rejected = bool(route_state["reject_renewals"] and len(route_state["posts"]) >= 1)
        route_state["posts"].append({
            "path": path,
            "at": time.monotonic(),
            "rejected": rejected,
        })
        if rejected:
            route.fulfill(
                status=403,
                headers={
                    "Content-Type": "application/json",
                    "Cache-Control": "no-store",
                },
                body=json.dumps({"detail": "Qualification direct ticket renewal rejected"}),
            )
        else:
            route.continue_()

    def ticket_response(response):
        request = response.request
        if request.method != "POST":
            return
        path = urllib.parse.urlsplit(response.url).path
        if path != expected_ticket_path:
            return
        # Check each actual Set-Cookie before a later renewal replaces it.
        # Only retain the verdict in diagnostics.
        dedicated_signature = False
        if response.status == 200:
            cookies = SimpleCookie(response.header_value("set-cookie") or "")
            cookie = cookies.get(controller_api._MEDIA_CONTENT_TICKET_COOKIE)
            audience = controller_api._MEDIA_CONTENT_TICKET_AUDIENCE
            dedicated_signature = (
                cookie is not None and cookie["path"] == expected_content_path
                and verify_jwt(cookie.value, media_public_key, expected_audience=audience) is not None
                and verify_jwt(cookie.value, controller_public_key, expected_audience=audience) is None
            )
        route_state["responses"].append({
            "path": path,
            "status": response.status,
            "dedicated_signature": dedicated_signature,
            "at": time.monotonic(),
        })

    try:
        page.route("**/api/v1/media/offers/*/content-ticket", ticket_route)
        page.on("response", ticket_response)
        search_and_select_fixture(page, FIXTURE_TITLE)
        started = time.monotonic()
        wait_button(page, r"^Start over$", timeout=10).click()
        open_entry, open_request = wait_for_open_session(page, observations, timeout=30)
        if open_request.get("offer_id") != offer.offer_id:
            raise SystemExit(
                "Direct ticket renewal scenario did not open the expected direct offer: "
                f"open_request={open_request}"
            )
        playing_state = wait_playing_video(page, timeout=30)
        if playing_state["currentTime"] > 2:
            raise SystemExit("Start over resumed saved progress instead of starting from zero.")
        checkpoint(page, "start-over", started, surface=page.locator("video"))
        print(f"Start over decoded at {playing_state['currentTime']:.2f}s.")
        wait_video_advance(page, playing_state["currentTime"], delta=0.4, timeout=12)

        renewal_deadline = time.monotonic() + 12
        while time.monotonic() < renewal_deadline:
            responses = route_state["responses"]
            if len(responses) >= 2:
                break
            page.wait_for_timeout(100)
        responses = route_state["responses"]
        if len(responses) < 2 or any(entry["status"] != 200 for entry in responses[:2]):
            raise SystemExit(
                "Browser did not successfully reissue the direct content ticket while playing: "
                f"posts={route_state['posts']}, responses={responses}"
            )
        if not all(entry["dedicated_signature"] for entry in responses[:2]):
            raise SystemExit("Initial or renewed browser ticket failed dedicated signing key checks.")
        if route_state["posts"][0]["path"] != expected_ticket_path or (
            route_state["posts"][1]["path"] != expected_ticket_path
        ):
            raise SystemExit(
                "Browser ticket reissue did not POST the exact same offer path: "
                f"posts={route_state['posts']}"
            )
        renewal_delay = route_state["posts"][1]["at"] - route_state["posts"][0]["at"]
        shortened_delay = DIRECT_RENEWAL_TICKET_TTL_SECONDS * 0.75
        if not (1.0 <= renewal_delay <= DIRECT_RENEWAL_TICKET_TTL_SECONDS + 1.0):
            raise SystemExit(
                "Browser ticket renewal did not follow the controlled short TTL: "
                f"delay={renewal_delay:.2f}s expected~{shortened_delay:.2f}s"
            )

        # Successful same-offer reissue must not replace the player/lease or stop
        # media advancement.
        after_renewal = video_state(page)
        if after_renewal is None or after_renewal["paused"]:
            raise SystemExit("Direct playback paused after successful ticket renewal.")
        current_src = page.locator("video").first.evaluate(
            "video => video.currentSrc || video.src || ''"
        )
        if urllib.parse.urlsplit(current_src).path != expected_content_path:
            raise SystemExit(
                "Ticket renewal changed direct playback away from the selected offer: "
                f"currentSrc={current_src!r}"
            )
        wait_video_advance(page, after_renewal["currentTime"], delta=0.4, timeout=10)
        if any(entry.get("status") == 200 for entry in observations["open_sessions"]) and (
            len(observations["open_sessions"]) != 1
        ):
            raise SystemExit(
                "Ticket renewal unexpectedly reopened the playback lease: "
                f"opens={observations['open_sessions']}"
            )
        print(
            "Dedicated signing key verified for initial and renewed browser tickets; reissued at "
            f"{renewal_delay:.2f}s for the same offer; playback continued on lease "
            f"{open_entry.get('session_id')}."
        )

        # The next renewal is rejected.  Playback, source and lease must stop,
        # and no later renewal may be attempted after teardown.
        route_state["reject_renewals"] = True
        rejection_deadline = time.monotonic() + 12
        while time.monotonic() < rejection_deadline:
            responses = route_state["responses"]
            if len(responses) >= 3 and responses[2]["status"] == 403:
                break
            page.wait_for_timeout(100)
        responses = route_state["responses"]
        if len(responses) < 3 or responses[2]["status"] != 403:
            raise SystemExit(
                "The injected renewal rejection was not observed in the browser: "
                f"posts={route_state['posts']}, responses={responses}"
            )
        if not route_state["posts"][2]["rejected"]:
            raise SystemExit("Qualification rejection route did not reject the renewal POST.")
        page.wait_for_function(
            """() => {
              const video = document.querySelector('video');
              return video && video.paused === true;
            }""",
            timeout=8_000,
        )
        stopped_state = page.evaluate(
            """() => {
              const video = document.querySelector('video');
              return video ? {
                paused: video.paused,
                src: video.getAttribute('src'),
                currentSrc: video.currentSrc || '',
              } : null;
            }"""
        )
        if stopped_state is None or not stopped_state["paused"] or stopped_state["src"]:
            raise SystemExit(
                "Rejected direct ticket renewal did not stop/clear the media element: "
                f"state={stopped_state}"
            )
        lease_deadline = time.monotonic() + 6
        closed_lease = None
        session_id = open_entry.get("session_id")
        while time.monotonic() < lease_deadline:
            try:
                get_status, _headers, get_payload = api_request(
                    origin, "GET",
                    f"/api/v1/media/playback?session_id={urllib.parse.quote(str(session_id), safe='')}",
                    token=viewer_token,
                )
            except Exception:
                get_status, get_payload = 0, None
            if (
                get_status == 200 and isinstance(get_payload, dict)
                and get_payload.get("active") is False
                and get_payload.get("state") == "closed"
            ):
                closed_lease = get_payload
                break
            page.wait_for_timeout(100)
        if closed_lease is None:
            raise SystemExit(
                "Rejected direct ticket renewal did not close the active playback lease: "
                f"session_id={session_id}"
            )
        body_text = page.locator("body").inner_text()
        if "Playback stopped" not in body_text or "ticket renewal" not in body_text.lower():
            raise SystemExit(
                "Rejected direct ticket renewal did not show a visible stopped error."
            )
        post_stop_posts = len(route_state["posts"])
        post_stop_responses = len(route_state["responses"])
        page.wait_for_timeout(3_500)
        if (
            len(route_state["posts"]) != post_stop_posts
            or len(route_state["responses"]) != post_stop_responses
        ):
            raise SystemExit(
                "Browser attempted another direct ticket renewal after stopping playback: "
                f"posts_before={post_stop_posts}, posts_after={len(route_state['posts'])}, "
                f"responses_before={post_stop_responses}, responses_after={len(route_state['responses'])}"
            )
        assert_lease_secret_not_exposed(page, lease_secret_holder)
        print(
            "Rejected direct ticket renewal stopped media and closed the lease "
            f"(session_id={session_id}); no further renewal POST occurred after stop."
        )
        return {
            "session_id": session_id,
            "renewal_delay_seconds": renewal_delay,
            "ticket_posts": post_stop_posts,
        }
    finally:
        try:
            context.close()
        finally:
            browser.close()


def check_resume_labels(section, items) -> None:
    """Check visible and accessible choices against the actual shelf response."""
    from playwright.sync_api import expect

    rows = section.get_by_role('listitem')
    expect(rows).to_have_count(len(items))
    for index, item in enumerate(items):
        row = rows.nth(index)
        resume = row.get_by_role('button', name='Resume', exact=True)
        saved = row.evaluate('(_, value) => new Date(value).toLocaleString()', item['updated_at'])
        expect(row).to_contain_text(f'Choice {index + 1} ·')
        # textContent includes closed disclosures too.
        text = row.text_content()
        for key in ('work_id', 'edition_id'):
            assert item[key] not in text, f'Continue Watching exposed {key}'
        expect(row).to_contain_text(f'Progress saved {saved}')
        description = resume.evaluate('''button => document.getElementById(
            button.getAttribute('aria-describedby'))?.innerText''')
        assert description and item['title'] in description and f'Choice {index + 1} ·' in description
        assert saved in description


def qualify_continue_watching_resume(
    playwright, browser_candidates, origin: str, viewer_token: str, offer,
    *, dedicated_media: bool, saved_position_ms: int,
) -> dict:
    observations = create_observations()
    lease_secret_holder: dict[str, str | None] = {"value": None}
    browser, context, page = open_ui_media_page(
        playwright, browser_candidates, origin, observations, lease_secret_holder,
        dedicated_media=dedicated_media, label="Restart viewer",
    )
    try:
        continue_section = page.locator(
            'section[aria-labelledby="media-continue-watching-heading"]'
        )
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if continue_section.count() > 0 and continue_section.first.is_visible():
                break
            page.wait_for_timeout(100)
        else:
            raise SystemExit("Media page did not expose the visible Continue Watching section.")
        title = continue_section.get_by_text(FIXTURE_TITLE, exact=True).first
        try:
            title.wait_for(timeout=12_000)
        except Exception:
            body_text = continue_section.inner_text()[:400]
            raise SystemExit(
                "Continue Watching did not show the saved fixture after restart: "
                f"{body_text!r}"
            )
        continue_item = title.locator("xpath=ancestor::li[1]")
        resume_button = continue_item.get_by_role("button", name="Resume", exact=True).first
        resume_deadline = time.monotonic() + 10
        while time.monotonic() < resume_deadline:
            if resume_button.count() > 0 and resume_button.is_visible() and resume_button.is_enabled():
                break
            page.wait_for_timeout(100)
        else:
            raise SystemExit("Visible Continue Watching Resume control was not enabled.")
        started = time.monotonic()
        resume_button.click()
        saved = saved_position_ms // 1000
        page.get_by_text(f"Start playback resumes at {saved // 60}:{saved % 60:02d}.", exact=True).wait_for()
        checkpoint(page, "resume-choice", started, surface=page.locator("#media-selection").locator(".."))
        started = time.monotonic()
        wait_button(page, r"^Start playback$", timeout=10).click()

        open_entry, open_request = wait_for_open_session(page, observations, timeout=25)
        lease_session_id = open_entry["session_id"]
        lease_generation = open_entry["generation"]
        if (
            open_request.get("offer_id") != offer.offer_id
            or open_request.get("encoder_id") != "direct"
            or open_request.get("destination_id") != "default"
        ):
            raise SystemExit(
                "Continue Watching resume lease did not bind the direct offer/encoder/destination: "
                f"{open_request}"
            )
        playing_state = wait_playing_video(page, timeout=20)
        checkpoint(page, "resumed", started, surface=page.locator("video"))
        saved_seconds = saved_position_ms / 1000.0
        if not saved_seconds - 1.5 <= playing_state["currentTime"] <= saved_seconds + 10.0:
            raise SystemExit(
                "Continue Watching Resume/Start did not resume near the saved position: "
                f"saved={saved_seconds:.2f}s player={playing_state['currentTime']:.2f}s"
            )
        advanced_state = wait_video_advance(
            page, playing_state["currentTime"], delta=0.8, timeout=12,
        )
        observed = validate_lease_binding(
            page, origin, viewer_token, lease_session_id, open_request,
            expected_state="playing", min_position_ms=saved_position_ms - 1500,
            timeout=15,
        )
        if observations["page_errors"]:
            raise SystemExit(f"Media page raised uncaught browser errors: {observations['page_errors']}")
        assert_lease_secret_not_exposed(page, lease_secret_holder)
        print(
            "Restart Continue Watching resume qualified via visible Resume and Start controls: "
            f"saved={saved_seconds:.2f}s, started={playing_state['currentTime']:.2f}s, "
            f"advanced={advanced_state['currentTime']:.2f}s, lease generation={lease_generation}, "
            f"binding offer/encoder/destination="
            f"{observed['offer_id'].split(':', 1)[0]}/{observed['encoder_id']}/{observed['destination_id']}."
        )
        return {
            "browser": browser, "context": context, "page": page,
            "observations": observations, "secret_holder": lease_secret_holder,
            "session_id": lease_session_id, "generation": lease_generation,
            "open_request": open_request, "observed": observed,
        }
    except BaseException:
        try:
            context.close()
        finally:
            browser.close()
        raise


def household(playwright, candidates, origin, index_path):
    import sqlite3
    from playwright.sync_api import TimeoutError as PlaywrightTimeout
    probe = os.environ.get('TRIAL', 'switch')
    altered = {'wrong-work', 'wrong-edition', 'wrong-duration', 'wrong-watched', 'wrong-completion'}
    held_reads = {'readback-switch', 'readback-logout', 'readback-late401', 'readback-current401'}
    rewatch = held_reads | {'stale-watched', 'same-time', 'bad-time', 'missing-time', 'rewatch', 'fresh-looking',
               'readback-denied', 'readback-switch', 'wrong-scope', 'readback-old'}
    extra = altered | rewatch | {'mismatch', 'empty', 'malformed', 'title', 'title-reject', 'switch-final', 'post-late401', 'post-current401', 'lost-final', 'watched'}
    mode = 'hold-final' if probe in extra else probe
    print('Independent case', probe)
    real_rows = []
    assert mode in {'rapid', 'delay-a-stop', 'delay-b-stop', 'shelf', 'selected', 'restart',
                    'rewind', 'switch', 'progress-switch', 'deny-prior', 'stall-prior', 'early-reader',
                    'reject-final', 'hold-final'}
    print('TRIAL', mode)
    held_pause = []
    saves = {}
    acks = {}
    progress_reads = {}
    stops = []
    shelves = {}
    api = origin + '/api/v1/media/'

    def db():
        with sqlite3.connect(index_path.as_uri() + '?mode=ro', uri=True) as conn:
            rows = conn.execute('SELECT position_ms FROM media_playback_progress').fetchall()
        assert len(rows) <= 1
        return rows[0][0] if rows else 0

    def frames(page):
        page.evaluate('() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))')

    def hold(page, endpoint, held, action):
        def delay(route):
            response = route.fetch(max_redirects=0)
            assert response.status == 200
            held.append((route, response))
            page.evaluate('window.arrived = true')
        page.evaluate('window.arrived = false')
        page.route(api + endpoint, delay, times=1)
        action()
        page.wait_for_function('window.arrived', timeout=5000)
        print('held', endpoint, 'db_ms', db())

    def release(held):
        route, response = held.pop()
        route.fulfill(response=response)
    """Sequential, UI-only, no token injection or direct controller reads."""
    browsers = []
    pages = []
    errors = []
    counts = {}

    def profile(name, username=USERNAME, password=PASSWORD):
        saves[name] = []
        acks[name] = []
        progress_reads[name] = []
        shelves[name] = []
        counts[name] = {'reads': 0, 'opens': 0}
        browser, _, page = open_ui_media_page(
            playwright, candidates, origin, counts[name], {}, dedicated_media=False, label=name,
            username=username, password=password, ui_only=True,
        )
        browsers.append(browser)
        pages.append(page)
        page.context.new_cdp_session(page).send('Emulation.setFocusEmulationEnabled', {'enabled': False})
        page.on('pageerror', lambda _: errors.append(name))
        def saving(request):
            if request.url == api + 'progress' and request.method == 'POST':
                saves[name].append(request.post_data_json['position_ms'])
                print(name, 'POST_ms', saves[name][-1])
        page.on('request', saving)
        def observe_save(response):
            if response.url == origin + '/api/v1/media/progress' and response.request.method == 'POST':
                print(name, 'ack', response.status, response.request.post_data_json['position_ms'])
                if response.ok:
                    acks[name].append(response.request.post_data_json['position_ms'])
                    if (probe == 'mismatch' or probe in rewatch) and response.status == 200:
                        real_rows.append(response)
            if response.url.startswith(api + 'progress?') and response.ok:
                row = response.json()['progress']
                progress_reads[name].append(row['position_ms'] if row else 0)
        page.on('response', observe_save)
        return page

    def shelf(page):
        return page.get_by_role('region', name='Continue Watching', exact=True)

    def background(page):
        other = page.context.new_page()
        other.bring_to_front()
        page.wait_for_function('!document.hasFocus()', timeout=3000)
        return other

    def foreground(name, page, other, expected, phase='idle'):
        started = time.monotonic()
        before = counts[name].copy()
        if expected:
            with page.expect_response(lambda r: r.url == api + 'continue-watching') as read:
                page.bring_to_front()
            response = read.value
            if response.ok:
                items = response.json()['items']
                check_resume_labels(shelf(page), items)
                shelves[name].append(items[0]['position_ms'])
                print(name, 'shelf_GET_ms', shelves[name][-1], 'db_ms', db())
        else:
            page.bring_to_front()
        page.wait_for_function('document.hasFocus()', timeout=3000)
        page.bring_to_front()
        frames(page)
        delta = counts[name]['reads'] - before['reads']
        print(f'{name} {phase}: foreground reads={delta}, opens={counts[name]["opens"] - before["opens"]}, visibility={page.evaluate("document.visibilityState")}')
        if phase == 'idle':
            checkpoint(page, f'{name}-foreground-{before["opens"]}', started, surface=shelf(page))
        other.close()
        if delta != expected or counts[name]['opens'] != before['opens']:
            raise SystemExit(f'{name}: expected {expected} shelf reads and no automatic open on return.')

    def idle():
        for page in pages:
            page.wait_for_function("""() => {
              const v = document.querySelector('video');
              return v && v.paused && !v.getAttribute('src') && v.readyState === 0;
            }""", timeout=3000)

    def start(page, label, expected, started, restart=False):
        idle()
        name = 'A' if page == pages[0] else 'B'
        reads = len(progress_reads[name])
        page.get_by_role('button', name='Start over' if restart else 'Start playback', exact=True).click()
        state = wait_playing_video(page)
        actual = progress_reads[name][reads:]
        print(label, 'start_GET_ms', actual)
        assert actual == ([] if restart else [round(expected * 1000)])
        elapsed = state['currentTime']
        if abs(elapsed - expected) > 0.7:
            raise SystemExit(f'{label}: expected {expected:.2f}s, got {elapsed:.2f}s')
        wait_video_advance(page, elapsed, delta=0.5)
        if sum(not video_state(p)['paused'] for p in pages) != 1:
            raise SystemExit('Expected one playing profile.')
        print(f'{label}: started at {elapsed:.3f}s, previous checkpoint {expected:.3f}s')
        checkpoint(page, label, started, surface=page.locator('video'))

    def notice(page, text, label):
        status = page.get_by_role('status', name='Progress save', exact=True)
        status.filter(has_text=text).wait_for(timeout=4000)
        assert status.get_attribute('aria-live') == 'polite' and status.get_attribute('aria-atomic') == 'true'
        assert status.inner_text().startswith(text)
        print(label, status.inner_text())
        if directory := os.environ.get('OZMA_MEDIA_EVIDENCE_DIR'):
            page.screenshot(path=Path(directory) / f'{label}.png')
        assert status.evaluate('el => el.getBoundingClientRect().top >= 0 && el.getBoundingClientRect().bottom <= innerHeight')

    held_final = []

    def stop(page, label, target=None):
        if target is not None:
            if mode in ('deny-prior', 'stall-prior', 'reject-final', 'hold-final') and label == 'a-stop':
                # Hold the actual outgoing Pause request without sending it to the server.
                def block(route):
                    assert route.request.method == 'POST'
                    held_pause.append(route)
                    page.evaluate('window.pauseBlocked = true')
                page.route(api + 'progress', block, times=1)
                click_transport_button(page, 'Pause')
                page.wait_for_function('window.pauseBlocked', timeout=3000)
            elif mode == 'delay-' + label or (mode in ('progress-switch', 'early-reader') and label == 'a-stop'):
                hold(page, 'progress', held_pause, lambda: click_transport_button(page, 'Pause'))
            else:
                click_transport_button(page, 'Pause')
            page.wait_for_function("document.querySelector('video').paused")
            slider = page.get_by_role('slider', name='Seek position')
            slider.press('Home')
            for _ in range(target // 3):
                slider.press('PageUp')  # 10% of the 30-second fixture.
            if abs(float(slider.input_value()) - target) > .1:
                raise SystemExit(f'Seek slider did not reach {target}s.')
            click_transport_button(page, 'Seek')
            page.wait_for_function("""target => {
              const v = document.querySelector('video');
              return !v.seeking && Math.abs(v.currentTime - target) < 0.1;
            }""", arg=target)
            click_transport_button(page, 'Play')
            wait_video_advance(page, target, delta=.65)
        # Scroll before sampling: Playwright's actionability wait while scrolling
        # can otherwise include additional playback before the actual Stop click.
        stop_button = wait_transport_button(page, 'Stop')
        if mode in ('reject-final', 'hold-final') and label == 'a-stop':
            def hold_final(route):
                assert route.request.method == 'POST'
                response = route.fetch(max_redirects=0) if mode == 'hold-final' and probe not in ('stale-watched','fresh-looking','mismatch','empty','malformed','title-reject') else None
                held_final.append((route, response))
                page.evaluate('window.finalBlocked = true')
            page.route(api + 'progress', hold_final, times=1)
        stop_button.scroll_into_view_if_needed()
        position = video_state(page)['currentTime']
        started = time.monotonic()
        stop_button.evaluate("el => el.addEventListener('click', () => window.stopAt = document.querySelector('video').currentTime, {capture:true,once:true})")
        stop_button.click()
        page.get_by_text('Playback stopped.', exact=True).wait_for()
        idle()
        position = page.evaluate('window.stopAt')
        name = label[0].upper()
        if mode in ('progress-switch', 'deny-prior', 'stall-prior', 'early-reader', 'reject-final', 'hold-final') and label == 'a-stop':
            print(label, 'actual_click_ms', round(position*1000), 'held_db_ms', db())
            return position
        stops.append((name, round(position * 1000)))
        print(label, 'actual_click_ms', round(position*1000), 'db_ms', db())
        if not held_pause:
            checkpoint(page, label, started, surface=page.get_by_text('Playback stopped.', exact=True))
        if held_pause:
            assert not any(abs(p-position*1000)<50 for p in saves[name])
            release(held_pause)
        print(f'{label}: stopped near {position:.3f}s; all profiles idle')
        return position

    def resume(page, label, position, select_only=False):
        started = time.monotonic()
        section = shelf(page)
        section.get_by_text(FIXTURE_TITLE, exact=True).wait_for()
        match = re.search(r'(\d+)% watched', section.inner_text())
        assert match
        assert abs(int(match[1]) - position / 30 * 100) <= 1
        print(label, 'previous_stop_ms', round(position*1000), 'rendered_pct', match[1], 'db_ms', db())
        checkpoint(page, label + '-shelf', started, surface=section)
        started = time.monotonic()
        with page.expect_response(lambda r: r.url.startswith(api + 'progress?')) as selection:
            section.get_by_role('button', name='Resume', exact=True).click()
        selected = selection.value.json()['progress']['position_ms']
        assert selected == db() and abs(selected - position*1000) <= 50
        print(label, 'selection_GET_ms', selected, 'db_ms', db())
        page.get_by_role('heading', name=FIXTURE_TITLE, exact=True).wait_for()
        page.get_by_text(re.compile(r'Start playback resumes at 0:\d+')).wait_for()
        print(f'{label}: shelf shows {match[0]}')
        if select_only:
            return selected / 1000
        start(page, label, selected / 1000, started)

    def expire_and_sign_in(page, route):
        documents = []
        opens = counts['A']['opens']
        prior = list(saves['A'])
        def observe(response):
            if response.request.resource_type == 'document' and response.request.frame == page.main_frame:
                documents.append((response.url, response.status))
        page.on('response', observe)
        with page.expect_response(lambda r: r.request.resource_type == 'document', timeout=5000) as navigation:
            route.fulfill(status=401, json={'detail':'synthetic expiry'})
        login = navigation.value
        print('Sign-in document status', login.status, 'at configured path', login.url == origin + '/ui/login')
        assert login.status == 200 and login.url == origin + '/ui/login'
        submit = page.get_by_role('button', name='Sign in', exact=True)
        submit.wait_for(timeout=5000)
        page.get_by_label('Username (optional)').fill(USERNAME)
        page.locator('input[type="password"]').fill(PASSWORD)
        with page.expect_response(lambda r: r.url == origin + '/api/v1/auth/token', timeout=5000) as signed:
            submit.click()
        assert signed.value.status == 200
        with page.expect_response(lambda r: r.url == api + 'continue-watching', timeout=5000) as shelf_read:
            page.get_by_role('link', name='Media').first.click(timeout=5000)
        assert shelf_read.value.status == 200
        shelf(page).get_by_role('button', name='Refresh').wait_for(timeout=5000)
        frames(page)
        assert documents == [(origin + '/ui/login', 200)]
        assert page.url == origin + '/ui/media' and not submit.is_visible()
        assert saves['A'] == prior and counts['A']['opens'] == opens and not errors
        print('One login document, visible form, login and authenticated shelf 200, no loop or playback')

    def switch_to_c(page):
        page.get_by_role('button', name='Logout').click()
        page.get_by_label('Username (optional)').fill(OTHER_USERNAME)
        page.locator('input[type="password"]').fill(OTHER_PASSWORD)
        page.get_by_role('button', name='Sign in', exact=True).click()
        page.get_by_role('link', name='Media').first.click()
        denial = shelf(page).get_by_role('alert').filter(has_text='not bound to this authenticated user')
        denial.wait_for()
        return denial

    try:
        a = profile('A')
        shelf(a).get_by_text('Nothing in progress.', exact=True).wait_for()
        started = time.monotonic()
        a.get_by_label('Search media', exact=True).fill(FIXTURE_TITLE)
        a.get_by_role('button', name='Search catalog', exact=True).click()
        results = a.get_by_role('list', name='Catalog results')
        results.get_by_text(FIXTURE_TITLE, exact=True).wait_for()
        results.get_by_role('button', name='Play', exact=True).click()
        a.get_by_role('heading', name=FIXTURE_TITLE, exact=True).wait_for()
        foreground('A', a, background(a), 0, 'selected')
        a.get_by_role('heading', name=FIXTURE_TITLE, exact=True).wait_for()
        started = time.monotonic()
        start(a, 'a-first', 0, started)
        playing = video_state(a)['currentTime']
        foreground('A', a, background(a), 0, 'playing')
        wait_video_advance(a, playing, delta=.3)
        if probe in rewatch:
            # Generate a genuine receipt for a different playback sample that
            # maps to the same watched checkpoint. Rewind before the held Stop.
            def seek_from_pause(seconds):
                slider = a.get_by_role('slider', name='Seek position')
                slider.press('Home')
                for _ in range(seconds // 3):
                    slider.press('PageUp')
                click_transport_button(a,'Seek')
                a.wait_for_function('t=>{const v=document.querySelector("video");return !v.seeking && Math.abs(v.currentTime-t)<.1}',arg=seconds)
                click_transport_button(a,'Play')
                wait_video_advance(a, seconds, delta=.35)
            click_transport_button(a,'Pause')
            a.get_by_role('status',name='Progress save').filter(has_text='Progress saved').wait_for()
            seek_from_pause(27)
            with a.expect_response(lambda r: r.url==api+'progress' and r.request.method=='POST' and r.ok) as old:
                click_transport_button(a,'Pause')
            old_body = old.value.json()
            assert old_body['progress']['watched'] and old_body['progress']['position_ms']==db()==30000
            status = a.get_by_role('status', name='Progress save', exact=True)
            status.filter(has_text='Marked as watched.').wait_for(timeout=4000)
            print('Genuine watched Pause sample',old.value.request.post_data_json['position_ms'],'stored',db())
            seek_from_pause(3)
        first = stop(a, 'a-stop', 27 if probe in rewatch or probe in ('watched', 'wrong-completion') else 9)
        if probe in rewatch:
            held_pause.pop().continue_()
            a.wait_for_function('window.finalBlocked',timeout=5000)
            route, response=held_final.pop()
            rewind = real_rows[-1].json()['progress']
            assert 3000 <= rewind['position_ms'] < 6000 and not rewind['watched']
            assert 27000 <= saves['A'][-1] < 30000 and abs(first*1000-saves['A'][-1]) <= 50
            print('Rewind persisted', rewind['position_ms'], 'Stop attempted', saves['A'][-1], 'forwarded', bool(response))
            assert 'Saving progress' in status.inner_text()
            if response is None:
                assert db() == rewind['position_ms']
                body = old_body
            else:
                body = response.json()
                assert body['progress']['watched'] and db() == 30000
            if probe == 'same-time':
                body['progress']['updated_at'] = rewind['updated_at']
            elif probe == 'bad-time':
                body['progress']['updated_at'] = '2099-02-30T00:00:00.000001+00:00'
            elif probe == 'missing-time':
                del body['progress']['updated_at']
            elif probe == 'wrong-scope':
                body['progress']['principal_scope'] = 'different-fixture'
            elif probe == 'fresh-looking':
                body['progress']['updated_at'] = '2099-01-01T00:00:00+00:00'
            reads = []
            def readback(r):
                assert r.request.method == 'GET'
                reads.append(True)
                if probe == 'readback-denied':
                    r.fulfill(status=403, json={'detail':'fixture denial'})
                elif probe == 'readback-old':
                    r.fulfill(status=200, json=old_body)
                elif probe in held_reads:
                    held_final.append((r, r.fetch(max_redirects=0)))
                    a.evaluate('window.readHeld = true')
                else:
                    r.continue_()
            a.route(api + 'progress?*', readback)
            route.fulfill(status=200,json=body)
            if probe in held_reads:
                a.wait_for_function('window.readHeld',timeout=5000)
                assert 'Saving progress' in status.inner_text()
                pending, genuine = held_final.pop()
                assert genuine.status == 200 and genuine.json()['progress'] == body['progress']
                if probe == 'readback-current401':
                    expire_and_sign_in(a, pending)
                elif probe == 'readback-logout':
                    a.get_by_role('button', name='Logout').click()
                    login = a.get_by_role('button', name='Sign in', exact=True)
                    login.wait_for(timeout=5000)
                    logout_url = a.url
                    pending.fulfill(status=401,json={'detail':'synthetic expiry'})
                    frames(a)
                    assert login.is_visible() and a.url == logout_url
                else:
                    denied = switch_to_c(a)
                    if probe == 'readback-late401':
                        pending.fulfill(status=401,json={'detail':'synthetic expiry'})
                    else:
                        pending.fulfill(response=genuine)
                    frames(a)
                    with a.expect_response(lambda r: r.url == api + 'continue-watching' and r.status == 403,timeout=5000):
                        shelf(a).get_by_role('button', name='Refresh').click(timeout=5000)
                    denied.wait_for(timeout=5000)
                    assert not status.inner_text().strip() and not errors
                assert len(saves['A']) == 5 and len(reads) == 1 and db() == 30000
                print('PASS:', probe, 'current 401 redirect' if probe == 'readback-current401' else 'stale response isolated')
                return
            status.filter(has_text=re.compile('Marked as watched|Could not confirm')).wait_for(timeout=4000)
            print('Status:',status.inner_text(),'db_ms',db(),'POSTs',saves['A'], 'final readbacks',len(reads))
            assert not errors and len(saves['A']) == 5 and counts['A']['opens'] == 1
            assert len(reads) == int(probe in ('rewatch','fresh-looking','readback-old','readback-denied'))
            status.scroll_into_view_if_needed()
            a.screenshot(path=Path(os.environ['OZMA_MEDIA_EVIDENCE_DIR'])/'stale-watched.png')
            if probe == 'rewatch':
                assert status.inner_text().startswith('Marked as watched.') and db() == 30000
            else:
                assert status.inner_text().startswith('Could not confirm'), 'FALSE SUCCESS: uncertain watched receipt after rewind'
            print('PASS:', probe)
            return
        if probe in extra:
            status = a.get_by_role('status', name='Progress save', exact=True)
            assert 'Saving progress' in status.inner_text()
            held_pause.pop().continue_()
            a.wait_for_function('window.finalBlocked', timeout=5000)
            assert len(held_final) == 1 and len(saves['A']) == 3
            final = saves['A'][-1]
            assert abs(first*1000-final) < 50 and 'Saving progress' in status.inner_text()
            route, response = held_final.pop()
            print('pending:', status.inner_text(), 'stop_ms', final, 'db_ms', db())
            if probe == 'post-current401':
                assert response.status == 200 and db() == final
                expire_and_sign_in(a, route)
                print('PASS: current POST 401 sign-in recovery')
                return
            if probe in ('title','title-reject'):
                a.get_by_label('Search media', exact=True).fill(HLS_FIXTURE_TITLE)
                a.get_by_role('button', name='Search catalog', exact=True).click()
                results.get_by_text(HLS_FIXTURE_TITLE, exact=True).wait_for(timeout=5000)
                results.get_by_role('button', name='Play', exact=True).click()
                a.get_by_role('heading', name=HLS_FIXTURE_TITLE, exact=True).wait_for(timeout=5000)
                print('different title selected, before settlement:', status.inner_text())
                assert FIXTURE_TITLE in status.inner_text() and HLS_FIXTURE_TITLE not in status.inner_text()
            if probe in ('switch-final', 'post-late401'):
                denied = switch_to_c(a)
                assert not status.inner_text().strip()
                if probe == 'post-late401':
                    with a.expect_response(lambda r: r.url == api + 'progress' and r.status == 401,timeout=5000):
                        route.fulfill(status=401,json={'detail':'synthetic expiry'})
                    with a.expect_response(lambda r: r.url == api + 'continue-watching' and r.status == 403,timeout=5000):
                        shelf(a).get_by_role('button', name='Refresh').click(timeout=5000)
                    denied.wait_for(timeout=5000)
                else:
                    route.fulfill(response=response)
                frames(a)
                assert denied.is_visible() and not status.inner_text().strip()
                assert counts['A']['opens'] == 1 and len(saves['A']) == 3 and not errors
                print('PASS: final response released after account switch, status empty, denial retained')
                return
            if probe == 'mismatch':
                prior = real_rows[-1].json()['progress']
                assert prior['position_ms'] == db() and db() != final and not prior['watched']
                print('replaying previous Pause body at', prior['position_ms'], 'instead of', final)
                route.fulfill(status=200, json={'progress': prior})
            elif probe == 'empty':
                assert db() != final
                route.fulfill(status=204, body='')
            elif probe == 'malformed':
                assert db() != final
                route.fulfill(status=200, content_type='application/json', body='{')
            elif probe in altered:
                assert response.status == 200
                row = response.json()['progress']
                assert row['position_ms'] == db()
                if probe == 'wrong-completion':
                    assert row['watched'] and db() == row['duration_ms'] and final < db()
                row.update({
                    'wrong-work': {'work_id': 'unrelated'},
                    'wrong-edition': {'edition_id': 'unrelated'},
                    'wrong-duration': {'duration_ms': row['duration_ms'] + 1},
                    'wrong-watched': {'watched': True},
                    'wrong-completion': {'position_ms': final},
                }[probe])
                route.fulfill(status=200, json={'progress': row})
            elif probe == 'title-reject':
                route.fulfill(status=403, json={'detail':'fixture refusal'})
            elif probe == 'lost-final':
                assert response.status == 200 and db() == final
                route.abort('failed')
            else:
                assert response.status == 200
                row = response.json()['progress']
                print('server returned_ms', row['position_ms'], 'watched', row['watched'])
                assert row['position_ms'] == db()
                if probe == 'watched':
                    assert row['watched'] and db() == row['duration_ms'] and final < db()
                route.fulfill(response=response)
            status.filter(has_text=re.compile('Progress saved|Could not confirm|Marked as watched')).wait_for(timeout=4000)
            text = status.inner_text()
            print('settled:', text, 'db_ms', db(), 'final_ms', final)
            assert len(saves['A']) == 3 and counts['A']['opens'] == 1 and not errors
            if probe.startswith('title'):
                assert a.get_by_role('heading', name=HLS_FIXTURE_TITLE, exact=True).is_visible()
                status.scroll_into_view_if_needed()
                a.screenshot(path=Path(os.environ['OZMA_MEDIA_EVIDENCE_DIR'])/'title.png', full_page=True)
                print('OTHER TITLE status scoped to previous title:', FIXTURE_TITLE in text)
            assert FIXTURE_TITLE in text and HLS_FIXTURE_TITLE not in text
            if probe == 'watched':
                assert text.startswith('Marked as watched.') and '0:27' not in text
            elif probe == 'title':
                assert text.startswith('Progress saved at 0:09.')
            else:
                assert text.startswith('Could not confirm'), 'FALSE SUCCESS: invalid or missing acknowledgement'
            print('PASS:', probe)
            return
        if mode in ('stall-prior', 'progress-switch', 'deny-prior', 'reject-final', 'hold-final'):
            notice(a, 'Saving progress at 0:09. Leaving this page now may lose progress.', 'stop-held')
        if mode in ('reject-final', 'hold-final'):
            held_pause.pop().continue_()
            a.wait_for_function('window.finalBlocked', timeout=5000)
            assert len(held_final) == 1 and len(saves['A']) == 3
            final = saves['A'][-1]
            assert abs(final - first*1000) <= 50 and acks['A'] == saves['A'][:-1]
            notice(a, 'Saving progress at 0:09.', 'final-pending')
            route, response = held_final.pop()
            if mode == 'reject-final':
                route.fulfill(status=403, json={'detail': 'fixture refusal'})
                notice(a, 'Could not confirm progress at 0:09.', 'final-unconfirmed')
                assert db() == acks['A'][-1] and db() != final
            else:
                assert response.status == 200 and db() == final
                route.fulfill(response=response)
                notice(a, 'Progress saved at 0:09.', 'final-confirmed')
                assert acks['A'] == saves['A']
            a.wait_for_timeout(1500)  # Bounded negative observation after settlement.
            assert len(saves['A']) == 3 and counts['A']['opens'] == 1 and not errors
            print('PASS:', mode, 'posts_ms', saves['A'], 'acks_ms', acks['A'], 'db_ms', db(), 'quiet_ms 1500')
            return
        if mode in ('deny-prior', 'stall-prior', 'early-reader'):
            old = db()
            assert 0 < old < 3000 and len(held_pause) == 1
            assert not any(abs(p-first*1000) <= 50 for p in saves['A'])
            if mode == 'early-reader':
                b = profile('B')
                resume(b, 'b-before-release', old/1000, select_only=True)
                print('Before release B selected old checkpoint', old)
            if mode == 'stall-prior':
                results.get_by_role('button', name='Play', exact=True).click()
                a.get_by_role('heading', name=FIXTURE_TITLE, exact=True).wait_for()
                assert progress_reads['A'][-1] == old
                reads = len(progress_reads['A'])
                with a.expect_response(lambda r: r.url.startswith(api + 'progress?'), timeout=6000) as fresh:
                    a.get_by_role('button', name='Start playback', exact=True).click()
                    try:
                        a.wait_for_function("!document.querySelector('video').paused", timeout=2000)
                    except PlaywrightTimeout:
                        assert len(progress_reads['A']) == reads and counts['A']['opens'] == 1
                        assert db() == old and len(held_pause) == 1
                        print('Start blocked for 2000 ms; zero new opens or Start progress reads')
                        notice(a, 'Start is waiting for progress to save. Leaving this page now may lose progress.', 'start-held')
                    else:
                        raise AssertionError('Unexpected start while previous save blocked')
                    held_pause.pop().abort('timedout')
                saved = fresh.value.json()['progress']['position_ms']
                assert saved == db() and abs(saved-first*1000) <= 50
                elapsed = wait_playing_video(a)['currentTime']
                assert abs(elapsed - first) < .7 and counts['A']['opens'] == 2
                print('After prior timeout Start read_ms', saved, 'playing_ms', round(elapsed*1000))
            else:
                with a.expect_response(lambda r: r.url == api + 'progress' and r.ok and
                                       abs(r.request.post_data_json['position_ms']-first*1000) <= 50,
                                       timeout=5000) as final:
                    if mode == 'deny-prior':
                        held_pause.pop().fulfill(status=403, json={'detail': 'fixture denial'})
                    else:
                        release(held_pause)
                saved = final.value.request.post_data_json['position_ms']
                assert db() == saved
                if mode == 'early-reader':
                    start(b, 'b-after-release', saved/1000, time.monotonic())
            matches = [p for p in saves['A'] if abs(p-first*1000) <= 50]
            assert matches == [saved] and saved in acks['A'] and not errors
            print('Verified queued Stop POST and persisted_ms', saved)
            if mode == 'deny-prior':
                notice(a, 'Progress saved at 0:09.', 'prior-denied-final-saved')
            if mode == 'stall-prior':
                assert 'Start is waiting' not in a.locator('body').inner_text()
            if mode != 'deny-prior':
                player = b if mode == 'early-reader' else a
                wait_video_advance(player, first, delta=.4)
                stop(player, 'b-final-stop' if mode == 'early-reader' else 'a-final-stop')
            print('PASS:', mode)
            return
        if mode == 'progress-switch':
            prior = list(saves['A'])
            denial = switch_to_c(a)
            release(held_pause)
            frames(a)
            assert denial.is_visible() and prior == saves['A'] and db() == prior[-1]
            assert not a.get_by_role('status', name='Progress save').inner_text().strip()
            checkpoint(a, 'account-cleared', started)
            assert counts['A'] == {'reads': 2, 'opens': 1} and not errors
            print('PASS: held Pause released after logout; zero queued writes as C, db_ms', db())
            return
        delayed_shelf = []
        if mode == 'shelf':
            hold(a, 'continue-watching', delayed_shelf, lambda: shelf(a).get_by_role('button',name='Refresh').click())
        if mode in ('selected', 'restart', 'rewind'):
            shelf(a).get_by_role('button', name='Refresh').click()
            previous = resume(a, 'a-selected', first, select_only=True)
        parked = background(a)
        b = profile('B')
        resume(b, 'b-resume', first)
        second = stop(b, 'b-stop', 3 if mode == 'rewind' else 18)
        if mode == 'shelf':
            foreground('A', a, parked, 0, 'loading')
            foreground('A', a, background(a), 0, 'loading-again')
            print('delayed shelf_GET_ms', delayed_shelf[0][1].json()['items'][0]['position_ms'], 'db_ms', db())
            with a.expect_response(lambda r: r.url == api + 'continue-watching' and r.ok
                                    and abs(r.json()['items'][0]['position_ms'] - second*1000) <= 50) as fresh:
                release(delayed_shelf)
            print('coalesced shelf_GET_ms', fresh.value.json()['items'][0]['position_ms'])
            shelf(a).get_by_text(FIXTURE_TITLE, exact=True).wait_for()
        elif mode in ('selected', 'restart', 'rewind'):
            foreground('A', a, parked, 0, 'selected')
        else:
            foreground('A', a, parked, 1)
        if mode in ('selected', 'restart', 'rewind'):
            print('a-return selected_ms', round(previous*1000), 'db_ms', db())
            assert abs(previous - second) > 3 and abs(db() - second*1000) <= 50
            start(a, 'a-return', 0 if mode == 'restart' else db() / 1000, time.monotonic(), mode == 'restart')
        else:
            resume(a, 'a-return', second)
        stop(a, 'a-final-stop')
        assert counts == {'A': {'reads': 3 if mode == 'shelf' else 2, 'opens': 2}, 'B': {'reads': 1, 'opens': 1}}
        for name, click in stops:
            matches = [p for p in saves[name] if abs(p-click) <= 50]
            assert len(matches) == 1 and matches[0] in acks[name], (name, click, saves[name], acks[name])
        assert db() == saves['A'][-1] and abs(db() - stops[-1][1]) <= 50
        assert saves == acks
        print('Stop clicks_ms', stops, 'acknowledged POSTs_ms', acks, 'progress GETs_ms', progress_reads)
        if mode != 'switch':
            assert not errors
            print('PASS:', mode, 'db_ms', db())
            return
        started = time.monotonic()
        c = profile('C', OTHER_USERNAME, OTHER_PASSWORD)
        section = shelf(c)
        section.get_by_role('alert').wait_for()
        foreground('C', c, background(c), 1)
        section.get_by_role('button', name='Refresh').click()
        section.get_by_role('alert').filter(has_text='Media playback is not bound to this authenticated user').wait_for()
        if (FIXTURE_TITLE in c.locator('body').inner_text() or '% watched' in section.inner_text()
                or section.get_by_role('button', name='Resume').count()):
            raise SystemExit('Unrelated viewer saw progress.')
        checkpoint(c, 'c-denied', started, surface=section)
        print('C: signed in, media binding denied; no title, progress or Resume action.')
        if counts != {'A': {'reads': 2, 'opens': 2}, 'B': {'reads': 1, 'opens': 1},
                      'C': {'reads': 3, 'opens': 0}}:
            raise SystemExit('Unexpected shelf or playback request counts.')
        print('Handoff request totals:', counts)
        # Hold a real, authorized shelf response across logout in the same tab.
        # No body inspection, credential handling or controller changes.
        held = []

        def delay(route):
            response = route.fetch(max_redirects=0)
            if response.status != 200:
                raise SystemExit('Expected an authorized shelf response before logout.')
            held.append((route, response))

        hold(a, 'continue-watching', held, lambda: shelf(a).get_by_role('button', name='Refresh').click())
        foreground('A', a, background(a), 0, 'loading')
        denial = switch_to_c(a)
        route, response = held.pop()
        route.fulfill(response=response)
        frames(a)
        if (not denial.is_visible() or FIXTURE_TITLE in a.locator('body').inner_text()
                or '% watched' in shelf(a).inner_text() or shelf(a).get_by_role('button', name='Resume').count()
                or counts['A'] != {'reads': 4, 'opens': 2}):
            raise SystemExit('Account switch exposed earlier progress or caused unexpected requests.')
        print('A signed out and C signed in on the same tab: stale read cancelled or ignored, denial retained.')
        if errors:
            raise SystemExit(f'Browser errors in profiles {errors}')
        print('PASS: sequential A to B to original A; C denied; all players stopped.')
    finally:
        print('UI requests:', counts)
        for browser in reversed(browsers):
            browser.close()


def main() -> None:
    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    if not ffmpeg or not ffprobe:
        raise SystemExit("FFmpeg and FFprobe are required to generate and probe the synthetic clip.")
    browser_candidates = sorted(
        (Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux64/chrome"),
    )
    if not browser_candidates:
        browser_candidates = sorted(
            (Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux/chrome"),
        )
    if not browser_candidates:
        raise SystemExit("A cached Playwright Chromium executable is required.")

    previous_env = {
        name: os.environ.get(name)
        for name in (
            "OZMA_MEDIA_SOURCE_ROOTS", "OZMA_MEDIA_HLS_ROOT", "OZMA_SEERR_API_KEY",
            "OZMA_MEDIA_HLS_VIDEO_ENCODER", "OZMA_MEDIA_HLS_GPU_INDEX",
        )
    }
    listener = server = server_thread = None
    browser = None
    try:
        with tempfile.TemporaryDirectory(prefix="ozma-media-intent-") as temporary:
            work = Path(temporary)
            source_root = work / "media"
            source_root.mkdir(mode=0o700)
            source = source_root / f"{FIXTURE_TITLE}.mp4"
            subprocess.run([
                ffmpeg, "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-t", "30", "-map", "0:v:0", "-map", "1:a:0",
                "-c:v", "libx264", "-preset", "ultrafast", "-crf", "18",
                "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
                "-colorspace", "bt709", "-color_range", "tv",
                "-c:a", "aac", "-b:a", "96k", "-movflags", "+faststart",
                "-y", str(source),
            ], check=True, timeout=60)
            source.chmod(0o600)
            probe = json.loads(subprocess.run([
                ffprobe, "-v", "error", "-show_entries",
                "stream=codec_type,codec_name,width,height:format=duration",
                "-of", "json", str(source),
            ], check=True, capture_output=True, text=True).stdout)
            video_stream = next(
                (stream for stream in probe.get("streams", []) if stream.get("codec_type") == "video"),
                None,
            )
            duration = float(probe.get("format", {}).get("duration", 0))
            if (
                video_stream is None or video_stream.get("codec_name") != "h264"
                or int(video_stream.get("width", 0)) != 640
                or int(video_stream.get("height", 0)) != 360
                or not 29.0 <= duration <= 31.0
            ):
                raise SystemExit("Synthetic FFmpeg clip did not have the expected H.264 640x360 shape.")

            subtitle_path = work / "captions.srt"
            subtitle_path.write_text(
                "1\n00:00:00,300 --> 00:00:23,500\nMEDIA INTENT CAPTION\n", encoding="utf-8",
            )
            hls_source = source_root / f"{HLS_FIXTURE_TITLE}.mp4"
            hls_duration = 24.0
            subprocess.run([
                ffmpeg, "-hide_banner", "-loglevel", "error",
                "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000",
                "-i", str(subtitle_path), "-t", f"{hls_duration:.0f}",
                "-map", "0:v:0", "-map", "1:a:0", "-map", "2:a:0", "-map", "3:s:0",
                "-c:v", "libx264", "-preset", "ultrafast", "-crf", "18",
                "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
                "-colorspace", "bt709", "-color_range", "tv",
                "-c:a", "aac", "-b:a", "96k", "-c:s", "mov_text",
                "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=jpn",
                "-metadata:s:s:0", "language=eng", "-movflags", "+faststart",
                "-y", str(hls_source),
            ], check=True, timeout=60)
            hls_source.chmod(0o600)
            hls_probe = json.loads(subprocess.run([
                ffprobe, "-v", "error", "-show_entries",
                "stream=codec_type,codec_name,width,height:format=duration",
                "-of", "json", str(hls_source),
            ], check=True, capture_output=True, text=True).stdout)
            hls_streams = hls_probe.get("streams", [])
            hls_audio = [stream for stream in hls_streams if stream.get("codec_type") == "audio"]
            hls_subtitles = [stream for stream in hls_streams if stream.get("codec_type") == "subtitle"]
            hls_actual_duration = float(hls_probe.get("format", {}).get("duration", 0))
            if (
                len(hls_audio) != 2 or len(hls_subtitles) != 1
                or hls_subtitles[0].get("codec_name") != "mov_text"
                or not 23.0 <= hls_actual_duration <= 25.0
            ):
                raise SystemExit(
                    "Synthetic HLS clip did not have two AAC tracks and one mov_text subtitle."
                )

            hls_root = work / "hls"
            hls_root.mkdir(mode=0o700)
            os.environ["OZMA_MEDIA_SOURCE_ROOTS"] = json.dumps([str(source_root)])
            os.environ["OZMA_MEDIA_HLS_ROOT"] = str(hls_root)
            # Deterministic local software encode; no GPU or network dependency.
            os.environ["OZMA_MEDIA_HLS_VIDEO_ENCODER"] = "libx264"
            os.environ.pop("OZMA_MEDIA_HLS_GPU_INDEX", None)
            os.environ.pop("OZMA_SEERR_API_KEY", None)

            index_path = work / "media-index.sqlite"
            index = MediaIndex(index_path)
            users = UserManager(work / "users.json")
            viewer = users.create_user(USERNAME, "Qualification Viewer", PASSWORD)
            other = users.create_user(OTHER_USERNAME, "Other Viewer", OTHER_PASSWORD)
            register_local_library(index, PRINCIPAL_SCOPE, roots=(source_root,))
            offers = index.list_delivery_offers(PRINCIPAL_SCOPE)
            offers_by_title = {}
            for candidate in offers:
                item = index.get_catalog_item(
                    PRINCIPAL_SCOPE, candidate.provider, candidate.provider_item_id,
                )
                if item is not None:
                    offers_by_title[item.get("title")] = candidate
            if set(offers_by_title) != {FIXTURE_TITLE, HLS_FIXTURE_TITLE}:
                raise SystemExit(
                    f"Expected the direct and multi-audio HLS offers, found {sorted(offers_by_title)}."
                )
            offer = offers_by_title[FIXTURE_TITLE]
            hls_offer = offers_by_title[HLS_FIXTURE_TITLE]
            keypair = IdentityKeyPair.generate()
            media_ticket_keypair = IdentityKeyPair.generate()

            app = build_controller_app(
                work, index, users, keypair, viewer.id, media_ticket_keypair=media_ticket_keypair,
            )
            listener, server, server_thread, port = start_controller(app)
            origin = f"http://127.0.0.1:{port}"
            if sys.argv[1:] == ['--household']:
                with sync_playwright() as playwright:
                    household(playwright, browser_candidates, origin, index_path)
                stop_controller(listener, server, server_thread)
                listener = server = server_thread = None
                return
            viewer_token = login_token(origin, USERNAME, PASSWORD)
            other_token = login_token(origin, OTHER_USERNAME, OTHER_PASSWORD)
            print(
                f"Started real authenticated controller on loopback with synthetic direct "
                f"{source.name} ({duration:.2f}s), multi-audio/subtitle {hls_source.name} "
                f"({hls_actual_duration:.2f}s), and local offers."
            )

            observations = create_observations()
            lease_secret_holder: dict[str, str | None] = {"value": None}

            # Choose the controller's media page. Prefer a dedicated /media
            # page when present; otherwise use the controller SPA route
            # /ui/media with its normal login page.
            media_probe_status, media_probe_headers, _probe_body = api_request(
                origin, "GET", "/media",
            )
            dedicated_media = (
                media_probe_status == 200
                and "text/html" in media_probe_headers.get("content-type", "").lower()
            )
            page_kind = "dedicated" if dedicated_media else "controller-spa"

            with sync_playwright() as playwright:
                browser, context, page = open_ui_media_page(
                    playwright, browser_candidates, origin, observations,
                    lease_secret_holder, dedicated_media=dedicated_media,
                    label="Direct viewer",
                )
                if not dedicated_media:
                    qualify_catalog_continuations(page)
                qualify_search_recovery(page, observations)
                search_and_select_fixture(page, FIXTURE_TITLE, existing_results=True)

                started = time.monotonic()
                deadline = time.monotonic() + 30
                start_button_clicked_at = None
                start_click_count = 0
                last_transport_play_click = 0.0
                while time.monotonic() < deadline:
                    now = time.monotonic()
                    start_button = find_button(page, r"^Start playback$")
                    if start_button is not None and (
                        start_button_clicked_at is None
                        or (
                            not observations["open_sessions"]
                            and now - start_button_clicked_at > 2.5
                            and start_click_count < 4
                        )
                    ):
                        start_button.click()
                        start_button_clicked_at = now
                        start_click_count += 1
                        page.wait_for_timeout(200)
                    state = video_state(page)
                    if (
                        state is not None and state["readyState"] >= 2
                        and state["videoWidth"] > 0 and state["error"] is None
                    ):
                        if not state["paused"] and state["currentTime"] > 0.05:
                            break
                        if (
                            state["paused"] and observations["open_sessions"]
                            and now - last_transport_play_click > 1.5
                        ):
                            # Start/resume only through the visible transport
                            # control; never call video.play() directly.
                            try:
                                play_control = wait_transport_button(
                                    page, "Play", timeout=1.0,
                                )
                                play_control.click()
                                last_transport_play_click = time.monotonic()
                            except SystemExit:
                                pass
                    page.wait_for_timeout(200)

                if not observations["open_sessions"]:
                    body_text = page.locator("body").inner_text()[:600]
                    raise SystemExit(
                        "Browser did not POST /api/v1/media/playback/open while starting playback: "
                        f"{body_text!r}"
                    )
                successful_opens = [
                    item for item in observations["open_sessions"]
                    if item["status"] == 200 and isinstance(item["session_id"], str)
                ]
                if not successful_opens:
                    raise SystemExit(
                        "Browser playback open was denied: "
                        f"{[{k: v for k, v in item.items()} for item in observations['open_sessions']]}"
                    )
                session_id = successful_opens[-1]["session_id"]
                generation = successful_opens[-1]["generation"]
                if not observations["open_requests"]:
                    raise SystemExit("Browser open request details were not observable.")
                open_request = observations["open_requests"][-1]

                # The exact compiled module must be served and actually
                # instantiated/dispatched, eagerly or lazily on playback start.
                wait_for_compiled_intent_core(page, observations, timeout=15.0)

                state = video_state(page)
                if state is None:
                    raise SystemExit("Media page did not expose a <video> element after starting playback.")
                if state["error"] is not None:
                    raise SystemExit(f"Browser media element failed with code {state['error']}.")

                # Playback must advance and decode the synthetic 640x360 clip.
                page.wait_for_function(
                    """() => {
                      const video = document.querySelector('video');
                      return video && !video.paused && video.readyState >= 2
                        && video.videoWidth === 640 && video.videoHeight === 360;
                    }""",
                    timeout=15_000,
                )
                start_state = video_state(page)
                check_player_visible(page)
                checkpoint(page, "direct-playing", started, surface=page.locator("video"))
                page.wait_for_function(
                    """startTime => {
                      const video = document.querySelector('video');
                      return video && !video.paused && video.currentTime >= startTime + 1.0;
                    }""",
                    arg=start_state["currentTime"], timeout=10_000,
                )
                advancing_state = video_state(page)
                if advancing_state["currentTime"] <= start_state["currentTime"] + 0.8:
                    raise SystemExit("Browser playback did not advance.")
                print(
                    f"Browser playback advanced from {start_state['currentTime']:.2f}s to "
                    f"{advancing_state['currentTime']:.2f}s at "
                    f"{advancing_state['videoWidth']}x{advancing_state['videoHeight']}; "
                    f"playback lease session_id={session_id} generation={generation}."
                )

                playing_observation = wait_for_observed_state(
                    page, origin, viewer_token, session_id,
                    lambda body: body.get("state") == "playing",
                    timeout=8, description="observed playing state",
                )
                print(
                    "Controller observed playing separately from player time: "
                    f"state={playing_observation['state']} sequence={playing_observation['sequence']} "
                    f"position_ms={playing_observation['position_ms']}."
                )

                # Pause through the visible transport control.
                click_transport_button(page, "Pause")
                page.wait_for_function(
                    "() => document.querySelector('video')?.paused === true", timeout=6_000,
                )
                paused_time_a = video_state(page)["currentTime"]
                page.wait_for_timeout(700)
                paused_time_b = video_state(page)["currentTime"]
                if abs(paused_time_b - paused_time_a) > 0.25:
                    raise SystemExit(
                        "Browser video did not stay paused: "
                        f"{paused_time_a:.3f}s -> {paused_time_b:.3f}s"
                    )
                paused_observation = wait_for_observed_state(
                    page, origin, viewer_token, session_id,
                    lambda body: body.get("state") == "paused"
                    and abs(int(body.get("position_ms", 0)) - paused_time_b * 1000) <= 2500,
                    timeout=8, description="observed paused state",
                )
                paused_events = [
                    item for item in observations["event_requests"]
                    if item.get("event") == "paused"
                ]
                if not paused_events:
                    raise SystemExit("Browser did not POST a paused playback event after pausing.")
                print(
                    f"Pause held at {paused_time_b:.2f}s; controller observed paused "
                    f"(sequence={paused_observation['sequence']}, "
                    f"position_ms={paused_observation['position_ms']})."
                )

                # Seek while paused through the visible range control and Seek button.
                seek_target = 12.0
                set_visible_seek_control(page, seek_target)
                click_transport_button(page, "Seek")
                page.wait_for_function(
                    """target => {
                      const video = document.querySelector('video');
                      return video && Math.abs(video.currentTime - target) <= 0.75;
                    }""",
                    arg=seek_target, timeout=10_000,
                )
                seek_state = video_state(page)
                if abs(seek_state["currentTime"] - seek_target) > 0.75:
                    raise SystemExit(
                        "Visible transport seek did not land near the requested position: "
                        f"requested={seek_target:.2f}s actual={seek_state['currentTime']:.2f}s"
                    )
                seek_observation = wait_for_observed_state(
                    page, origin, viewer_token, session_id,
                    lambda body: abs(int(body.get("position_ms", 0)) - seek_target * 1000) <= 2500,
                    timeout=8, description="observed seek position",
                )
                seek_events = [
                    item for item in observations["event_requests"]
                    if item.get("event") == "seeked"
                ]
                if not seek_events:
                    raise SystemExit("Browser did not POST a seeked playback event after seeking.")
                print(
                    f"Seeked to {seek_state['currentTime']:.2f}s; controller observed "
                    f"state={seek_observation['state']} sequence={seek_observation['sequence']} "
                    f"position_ms={seek_observation['position_ms']}."
                )

                # Resume after seek through the visible Play transport control.
                click_transport_button(page, "Play")
                page.wait_for_function(
                    "() => { const v = document.querySelector('video'); return v && !v.paused; }",
                    timeout=8_000,
                )
                resumed_from = video_state(page)["currentTime"]
                page.wait_for_function(
                    """fromTime => {
                      const video = document.querySelector('video');
                      return video && !video.paused && video.currentTime >= fromTime + 0.8;
                    }""",
                    arg=resumed_from, timeout=10_000,
                )
                resumed_state = video_state(page)
                wait_for_observed_state(
                    page, origin, viewer_token, session_id,
                    lambda body: body.get("state") == "playing"
                    and int(body.get("position_ms", 0)) >= int(resumed_from * 1000) - 500,
                    timeout=8, description="observed playing state after seek",
                )
                print(
                    f"Resumed after seek from {resumed_from:.2f}s to "
                    f"{resumed_state['currentTime']:.2f}s."
                )

                # Pause again through the visible transport control and verify
                # browser progress persistence.
                click_transport_button(page, "Pause")
                page.wait_for_function(
                    "() => document.querySelector('video')?.paused === true", timeout=6_000,
                )
                final_paused_state = video_state(page)
                final_paused_position = final_paused_state["currentTime"]

                progress_deadline = time.monotonic() + 12
                while time.monotonic() < progress_deadline:
                    if any(
                        item.get("status") == 200
                        and abs(int(item.get("position_ms") or 0) - final_paused_position * 1000) <= 3000
                        for item in observations["progress_posts"]
                    ):
                        break
                    save_button = find_button(page, r"^Save progress$")
                    if save_button is not None:
                        save_button.click()
                    page.wait_for_timeout(200)
                successful_progress = [
                    item for item in observations["progress_posts"]
                    if item.get("status") == 200
                ]
                if not successful_progress:
                    raise SystemExit(
                        "Browser did not persist progress through /api/v1/media/progress after "
                        f"pause/seek/resume: {observations['progress_posts']}"
                    )

                progress_query = urllib.parse.urlencode({
                    "work_id": offer.work_id,
                    "edition_id": offer.edition_id,
                    "provider_item_id": offer.provider_item_id,
                })
                progress_status, _headers, progress_payload = api_request(
                    origin, "GET", f"/api/v1/media/progress?{progress_query}",
                    token=viewer_token,
                )
                stored_progress = (
                    progress_payload.get("progress")
                    if isinstance(progress_payload, dict) else None
                )
                if progress_status != 200 or not isinstance(stored_progress, dict):
                    raise SystemExit(
                        "Authenticated GET /api/v1/media/progress did not return saved progress: "
                        f"HTTP {progress_status}."
                    )
                stored_position = int(stored_progress.get("position_ms", 0))
                if abs(stored_position - final_paused_position * 1000) > 3000:
                    raise SystemExit(
                        "Browser progress did not match the final paused player position: "
                        f"saved={stored_position}ms player={final_paused_position * 1000:.0f}ms"
                    )
                stored_index_progress = index.get_playback_progress(
                    PRINCIPAL_SCOPE, offer.work_id, offer.edition_id,
                )
                if (
                    stored_index_progress is None
                    or stored_index_progress["position_ms"] != stored_position
                ):
                    raise SystemExit("SQLite media index did not retain the browser progress.")
                print(
                    f"Browser saved progress at {final_paused_position:.2f}s "
                    f"(POST /api/v1/media/progress, {len(successful_progress)} accepted); "
                    f"GET progress and SQLite both report {stored_position}ms."
                )

                # Confirm the browser's own lease reads never expose the secret.
                if any(item.get("has_lease_token") for item in observations["browser_playback_gets"]):
                    raise SystemExit("A browser GET /api/v1/media/playback response included lease_token.")

                # Confirm the lease secret was not placed in page storage or URL.
                lease_secret = lease_secret_holder["value"]
                if lease_secret:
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
                        lease_secret,
                    )
                    lease_secret_holder["value"] = None
                    if leaked:
                        raise SystemExit(
                            "Playback lease secret was exposed in page DOM, URL, or browser storage."
                        )

                # Denials while this browser lease is active.
                conflict_status, _headers, conflict_payload = api_request(
                    origin, "POST", "/api/v1/media/playback/open", token=viewer_token,
                    body={
                        "offer_id": open_request["offer_id"],
                        "owner_id": open_request["owner_id"],
                        "encoder_id": open_request["encoder_id"],
                        "destination_id": open_request["destination_id"],
                    },
                )
                if conflict_status != 409:
                    raise SystemExit(
                        "A conflicting writer did not receive HTTP 409 without stealing the lease: "
                        f"HTTP {conflict_status}."
                    )
                if isinstance(conflict_payload, dict) and "lease_token" in conflict_payload:
                    raise SystemExit("Conflict response exposed a lease token.")

                next_sequence = int(seek_observation.get("sequence", 0)) + 1
                stale_token_status, _headers, _payload = api_request(
                    origin, "POST", "/api/v1/media/playback/event", token=viewer_token,
                    body={
                        "session_id": session_id,
                        "generation": generation,
                        "lease_token": "qualification-invalid-token",
                        "sequence": next_sequence,
                        "event": "heartbeat",
                        "position_ms": int(final_paused_position * 1000),
                    },
                )
                if stale_token_status != 403:
                    raise SystemExit(
                        "Playback event with an invalid lease token was not rejected with HTTP 403: "
                        f"HTTP {stale_token_status}."
                    )

                other_status, _headers, _payload = api_request(
                    origin, "GET",
                    f"/api/v1/media/playback?session_id={urllib.parse.quote(session_id, safe='')}",
                    token=other_token,
                )
                if other_status not in {403, 404}:
                    raise SystemExit(
                        "A different authenticated viewer could read the playback lease: "
                        f"HTTP {other_status}."
                    )
                anonymous_status, _headers, _payload = api_request(
                    origin, "GET",
                    f"/api/v1/media/playback?session_id={urllib.parse.quote(session_id, safe='')}",
                )
                if anonymous_status != 401:
                    raise SystemExit(
                        "An unauthenticated request could read the playback lease: "
                        f"HTTP {anonymous_status}."
                    )
                after_denials = wait_for_observed_state(
                    page, origin, viewer_token, session_id,
                    lambda body: body.get("session_id") == session_id,
                    timeout=5, description="unchanged playback lease after denials",
                )
                if after_denials["session_id"] != session_id:
                    raise SystemExit("A conflicting writer replaced the browser playback lease.")
                print(
                    "Denied conflicting writer (HTTP 409), invalid lease secret (HTTP 403), "
                    f"other viewer (HTTP {other_status}), and unauthenticated read "
                    f"(HTTP {anonymous_status}) without stealing the active session."
                )

                # Negative admission case: removing the real playback status
                # surface must make the live admission decision refuse Play
                # without any media effect, while Stop remains usable.
                paused_before_negative = video_state(page)
                admission_before = len(page.evaluate(
                    "() => (window.__ozmaQualifyWasm?.admissionCalls || [])"
                ))
                removed_status = page.evaluate(
                    """() => {
                      const el = document.querySelector('[aria-label="Playback status"]');
                      if (!el) return false;
                      el.remove();
                      return true;
                    }"""
                )
                if not removed_status:
                    raise SystemExit("Media page did not expose the playback status element to remove.")
                click_transport_button(page, "Play")
                admission_deadline = time.monotonic() + 5
                new_admissions = []
                while time.monotonic() < admission_deadline:
                    admission_calls_now = page.evaluate(
                        "() => (window.__ozmaQualifyWasm?.admissionCalls || [])"
                    )
                    new_admissions = admission_calls_now[admission_before:]
                    if new_admissions:
                        break
                    page.wait_for_timeout(50)
                if not new_admissions:
                    raise SystemExit("Removing playback status did not invoke the real admission gate.")
                last_admission = new_admissions[-1]
                if int(last_admission.get("result", 1)) != 0:
                    raise SystemExit(
                        f"Admission did not refuse after playback status removal: {last_admission}"
                    )
                try:
                    negative_payload = json.loads(str(last_admission.get("payload") or ""))
                except Exception as exc:
                    raise SystemExit(f"Negative admission payload was unreadable: {exc}") from exc
                if negative_payload.get("status_available") is not False:
                    raise SystemExit(
                        "Negative admission did not report status_available=false: "
                        f"{negative_payload}"
                    )
                page.wait_for_timeout(300)
                paused_after_negative = video_state(page)
                if paused_after_negative is None or not paused_after_negative["paused"]:
                    raise SystemExit("Playback started despite status_available=false refusal.")
                if abs(
                    float(paused_after_negative["currentTime"])
                    - float(paused_before_negative["currentTime"])
                ) > 0.25:
                    raise SystemExit("Refused Play changed media position after status removal.")
                transport_text = page.locator("body").inner_text()
                if "admission" not in transport_text.lower():
                    raise SystemExit(
                        "Refused Play after status removal did not show a visible admission error."
                    )
                stop_control = find_button(page, r"^Stop playback$|^Stop$")
                if stop_control is None:
                    raise SystemExit("Stop control was not mounted and operable after status removal.")
                stop_control.click()
                page.wait_for_function(
                    "() => document.querySelector('video')?.paused === true", timeout=5_000,
                )
                print(
                    "Negative runtime admission verified: playback status removal refused Play "
                    f"(admission result={last_admission.get('result')}, "
                    f"status_available={negative_payload.get('status_available')}) with no media "
                    "effect; mounted Stop remained operable."
                )

                context.close()
                browser.close()
                browser = None

                hls_result = qualify_hls_fixture(
                    playwright, browser_candidates, origin, viewer_token, hls_offer,
                    index, dedicated_media=dedicated_media,
                )
                original_ticket_ttl = controller_api._MEDIA_CONTENT_TICKET_EXPIRY_SECONDS
                controller_api._MEDIA_CONTENT_TICKET_EXPIRY_SECONDS = (
                    DIRECT_RENEWAL_TICKET_TTL_SECONDS
                )
                try:
                    qualify_direct_recovery(
                        playwright, browser_candidates, origin, viewer_token, offer,
                        dedicated_media=dedicated_media, progress_query=progress_query,
                        saved_ms=stored_position,
                    )
                    renewal_result = qualify_direct_ticket_renewal(
                        playwright, browser_candidates, origin, viewer_token, offer,
                        dedicated_media=dedicated_media,
                        media_public_key=media_ticket_keypair.public_key,
                        controller_public_key=keypair.public_key,
                    )
                finally:
                    controller_api._MEDIA_CONTENT_TICKET_EXPIRY_SECONDS = original_ticket_ttl
                # The isolated renewal scenario shares the viewer's direct
                # fixture, so its stop-time progress save must not replace the
                # main scenario's restart checkpoint.
                restore_status, _restore_headers, _restore_payload = api_request(
                    origin, "POST", "/api/v1/media/progress", token=viewer_token,
                    body={
                        "offer_id": offer.offer_id,
                        "position_ms": stored_position,
                        "duration_ms": int(stored_progress.get("duration_ms") or 30_000),
                    },
                )
                if restore_status != 200:
                    raise SystemExit(
                        "Could not restore the main fixture progress checkpoint after the "
                        f"isolated renewal scenario: HTTP {restore_status}."
                    )

            # Controller restart: leases are process-local and must fail closed,
            # while durable viewer progress remains available.
            stop_controller(listener, server, server_thread)
            listener = server = server_thread = None

            restarted_index = MediaIndex(index_path)
            restarted_app = build_controller_app(
                work, restarted_index, users, keypair, viewer.id,
                media_ticket_keypair=media_ticket_keypair,
            )
            listener, server, server_thread, port = start_controller(restarted_app)
            origin = f"http://127.0.0.1:{port}"

            old_status, _headers, old_payload = api_request(
                origin, "GET",
                f"/api/v1/media/playback?session_id={urllib.parse.quote(session_id, safe='')}",
                token=viewer_token,
            )
            if old_status not in {404, 409}:
                raise SystemExit(
                    "Controller restart did not reject the prior process-local playback lease: "
                    f"HTTP {old_status}."
                )
            restarted_progress_status, _headers, restarted_progress_payload = api_request(
                origin, "GET", f"/api/v1/media/progress?{progress_query}", token=viewer_token,
            )
            restarted_progress = (
                restarted_progress_payload.get("progress")
                if isinstance(restarted_progress_payload, dict) else None
            )
            if (
                restarted_progress_status != 200
                or not isinstance(restarted_progress, dict)
                or int(restarted_progress.get("position_ms", 0)) != stored_position
                or restarted_progress.get("work_id") != offer.work_id
                or restarted_progress.get("edition_id") != offer.edition_id
            ):
                raise SystemExit(
                    "Controller restart did not retain authenticated viewer progress: "
                    f"HTTP {restarted_progress_status}."
                )

            replacement_status, _headers, replacement_payload = api_request(
                origin, "POST", "/api/v1/media/playback/open", token=viewer_token,
                body={
                    "offer_id": open_request["offer_id"],
                    "owner_id": open_request["owner_id"] or PLAYBACK_OWNER_FALLBACK,
                    "encoder_id": open_request["encoder_id"],
                    "destination_id": open_request["destination_id"],
                },
            )
            replacement_sid = (
                replacement_payload.get("session_id")
                if isinstance(replacement_payload, dict) else None
            )
            replacement_generation = (
                replacement_payload.get("generation")
                if isinstance(replacement_payload, dict) else None
            )
            if (
                replacement_status != 200 or not isinstance(replacement_sid, str)
                or not isinstance(replacement_generation, int)
                or isinstance(replacement_generation, bool) or replacement_generation < 1
                or replacement_sid == session_id
            ):
                raise SystemExit(
                    "A fresh authenticated lease could not be opened after controller restart: "
                    f"HTTP {replacement_status}."
                )
            # Discard lease secret; this script never prints or stores it.
            if isinstance(replacement_payload, dict):
                replacement_payload.clear()

            replacement_read_status, _headers, replacement_read = api_request(
                origin, "GET",
                f"/api/v1/media/playback?session_id={urllib.parse.quote(replacement_sid, safe='')}",
                token=viewer_token,
            )
            if (
                replacement_read_status != 200 or not isinstance(replacement_read, dict)
                or replacement_read.get("session_id") != replacement_sid
                or replacement_read.get("state") != "opening"
                or "lease_token" in replacement_read
            ):
                raise SystemExit(
                    "Fresh post-restart playback lease did not read as an authorized opening state: "
                    f"HTTP {replacement_read_status}."
                )

            with sync_playwright() as resume_playwright:
                resume_info = qualify_continue_watching_resume(
                    resume_playwright, browser_candidates, origin, viewer_token, offer,
                    dedicated_media=dedicated_media, saved_position_ms=stored_position,
                )
                browser = resume_info["browser"]
                try:
                    resumed_sid = resume_info["session_id"]
                    resumed_generation = resume_info["generation"]
                    resumed_open = resume_info["open_request"]
                    authorized = restarted_index.authorize_delivery_offer(
                        PRINCIPAL_SCOPE, offer.offer_id,
                    )
                    if authorized is None:
                        raise SystemExit(
                            "Restored offer was not authorized before revocation check."
                        )
                    _restored_offer, grant = authorized
                    if not restarted_index.revoke_offer_grant(PRINCIPAL_SCOPE, grant.grant_id):
                        raise SystemExit(
                            "Could not revoke the fixture offer grant for the denial check."
                        )
                    revoked_read_status, _headers, _payload = api_request(
                        origin, "GET",
                        f"/api/v1/media/playback?session_id={urllib.parse.quote(resumed_sid, safe='')}",
                        token=viewer_token,
                    )
                    revoked_prior_read_status, _headers, _payload = api_request(
                        origin, "GET",
                        f"/api/v1/media/playback?session_id={urllib.parse.quote(replacement_sid, safe='')}",
                        token=viewer_token,
                    )
                    revoked_open_status, _headers, _payload = api_request(
                        origin, "POST", "/api/v1/media/playback/open", token=viewer_token,
                        body={
                            "offer_id": resumed_open.get("offer_id") or offer.offer_id,
                            "owner_id": resumed_open.get("owner_id") or PLAYBACK_OWNER_FALLBACK,
                            "encoder_id": resumed_open.get("encoder_id") or "direct",
                            "destination_id": resumed_open.get("destination_id") or "default",
                        },
                    )
                    revoked_event_status, _headers, _payload = api_request(
                        origin, "POST", "/api/v1/media/playback/event", token=viewer_token,
                        body={
                            "session_id": resumed_sid,
                            "generation": resumed_generation,
                            "lease_token": "qualification-invalid-token",
                            "sequence": 1,
                            "event": "heartbeat",
                            "position_ms": 0,
                        },
                    )
                    quoted_offer = urllib.parse.quote(offer.offer_id, safe="")
                    revoked_ticket_status, _headers, _payload = api_request(
                        origin, "POST",
                        f"/api/v1/media/offers/{quoted_offer}/content-ticket",
                        token=viewer_token,
                    )
                    revoked_content_status, _headers, _payload = api_request(
                        origin, "GET", f"/api/v1/media/offers/{quoted_offer}/content",
                        token=viewer_token,
                    )
                    if (
                        revoked_read_status not in {403, 404}
                        or revoked_prior_read_status not in {403, 404}
                        or revoked_open_status not in {403, 404}
                        or revoked_event_status not in {403, 404}
                        or revoked_ticket_status not in {403, 404}
                        or revoked_content_status not in {403, 404}
                    ):
                        raise SystemExit(
                            "Revoked grant did not deny continued playback lease/content access: "
                            f"read=HTTP {revoked_read_status}, prior_read=HTTP {revoked_prior_read_status}, "
                            f"open=HTTP {revoked_open_status}, event=HTTP {revoked_event_status}, "
                            f"ticket=HTTP {revoked_ticket_status}, content=HTTP {revoked_content_status}."
                        )
                finally:
                    try:
                        resume_info["context"].close()
                    finally:
                        resume_info["browser"].close()
                    browser = None

            if observations["page_errors"]:
                raise SystemExit(f"Media page raised uncaught browser errors: {observations['page_errors']}")

            observed_browser_gets = [
                item for item in observations["browser_playback_gets"]
                if item.get("session_id") == session_id
            ]
            ranged_content = [
                item for item in observations["content_requests"]
                if item.get("range") and item["status"] in {200, 206}
            ]
            print(
                f"Controller restart rejected the prior lease (HTTP {old_status}), retained "
                f"authenticated progress {stored_position}ms, and allowed fresh leases."
            )
            print(
                "Revoked grant denied continued playback lease read/open/event and "
                f"media delivery access (read={revoked_read_status}, "
                f"prior_read={revoked_prior_read_status}, open={revoked_open_status}, "
                f"event={revoked_event_status}, ticket={revoked_ticket_status}, "
                f"content={revoked_content_status})."
            )
            print(
                "Observed browser playback API traffic: "
                f"open=1, event_posts={len(observations['event_requests'])}, "
                f"browser_playback_gets={len(observed_browser_gets)}, "
                f"progress_posts={len(observations['progress_posts'])}, "
                f"ranged_content_requests={len(ranged_content)}, "
                f"hls_audio={hls_result['audio_stream_index']}, "
                f"hls_subtitle={hls_result['subtitle_stream_index']}."
            )
            print(
                "PASS: local loopback media-intent playback, compiled wasm page, pause/seek, "
                "progress, HLS alternate-track/subtitle playback, direct ticket renewal "
                "success/rejection, Continue Watching restart resume, playback-lease "
                "observation, denial, and restart checks completed."
            )
    finally:
        if browser is not None:
            try:
                browser.close()
            except Exception:
                pass
        if listener is not None and server is not None and server_thread is not None:
            try:
                stop_controller(listener, server, server_thread)
            except Exception:
                pass
        for name, value in previous_env.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value


if __name__ == "__main__":
    main()
