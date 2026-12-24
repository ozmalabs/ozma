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
    attach_page_observers(page, observations, lease_secret_holder)

    if dedicated_media:
        media_response = page.goto(origin + "/media", wait_until="domcontentloaded")
        if media_response is None or media_response.status >= 400:
            raise SystemExit(
                "Dedicated /media page did not load: "
                f"HTTP {media_response.status if media_response else 'none'}"
            )
        page.wait_for_timeout(500)
        if fill_login_form(page, USERNAME, PASSWORD):
            page.wait_for_timeout(500)
        if urllib.parse.urlsplit(page.url).path.rstrip("/") != "/media":
            page.goto(origin + "/media", wait_until="domcontentloaded")
            page.wait_for_timeout(300)
    else:
        page.goto(origin + "/ui/login", wait_until="domcontentloaded")
        try:
            page.get_by_label("Username (optional)").fill(USERNAME)
        except Exception:
            username_field = visible_locator(page, [
                'input[autocomplete="username"]', 'input[type="text"]',
            ])
            if username_field is not None:
                username_field.fill(USERNAME)
        password_field = visible_locator(page, [
            'input[type="password"]', 'input[autocomplete="current-password"]',
        ])
        if password_field is None:
            raise SystemExit("Controller login page did not expose a password field.")
        password_field.fill(PASSWORD)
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


def search_and_select_fixture(page, title: str) -> None:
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
    if search_input is not None:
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
    page.wait_for_timeout(300)
    item_title = page.get_by_text(title, exact=True)
    clicked_item_play = False
    if item_title.count() > 0:
        container = item_title.first.locator(
            "xpath=ancestor::li[1] | ancestor::article[1] | ancestor::tr[1]"
        )
        if container.count() > 0:
            play_in_item = container.get_by_role("button", name=re.compile(r"^Play$", re.I))
            if play_in_item.count() > 0:
                try:
                    if play_in_item.first.is_visible() and play_in_item.first.is_enabled():
                        play_in_item.first.click()
                        clicked_item_play = True
                except Exception:
                    pass
    if not clicked_item_play:
        play_button = find_button(page, r"^(Play|Play now|Open)$")
        if play_button is not None:
            play_button.click()
        else:
            page.get_by_text(re.compile(re.escape(title), re.I)).first.click()
    page.wait_for_timeout(500)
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
        audio_select.select_option(value=alternate_audio["value"])
        subtitle_select.select_option(value=chosen_subtitle["value"])
        if (
            audio_select.input_value() != alternate_audio["value"]
            or subtitle_select.input_value() != chosen_subtitle["value"]
        ):
            raise SystemExit("Visible HLS track selectors did not retain the chosen options.")
        page.wait_for_timeout(150)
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
        start_seconds = playing_state["currentTime"]
        advanced_state = wait_video_advance(page, start_seconds, delta=0.8, timeout=15)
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
        wait_button(page, r"^Start playback$", timeout=10).click()
        open_entry, open_request = wait_for_open_session(page, observations, timeout=30)
        if open_request.get("offer_id") != offer.offer_id:
            raise SystemExit(
                "Direct ticket renewal scenario did not open the expected direct offer: "
                f"open_request={open_request}"
            )
        playing_state = wait_playing_video(page, timeout=30)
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
        resume_button.click()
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
                search_and_select_fixture(page, FIXTURE_TITLE)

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
