#!/usr/bin/env python3
"""Qualify an explicit local cross-client media playback handoff.

The run creates a disposable, authenticated local Ozma media service from the
existing operator wrapper, scans one synthetic H.264/AAC clip, and drives two
real clients through the production controller APIs:

* Chromium through the real controller Media UI (Playwright, visible controls)
* the release ``ozma-media-native`` CLI with real headless mpv

The browser starts and advances, pauses and seeks, saves progress, and
explicitly releases its writer lease with ``closed``.  The native client then
plays the same exact edition from the saved controller progress and advances.
A fresh browser client resumes to the position saved by the native client.
The run also checks same-owner conflict denial, stale lease-token denial,
revoked-grant denial, and the 60-second lease lifetime with multiple heartbeats.

This exercises one local controller process only.  Writer exclusivity is
scoped to a viewer and named player in that process; nothing here establishes
cross-process fencing, physical receiver identity, or distributed authority.
No live provider, external URL, physical device, or host media configuration is
used.  Credentials and lease tokens are held in memory (or the private temporary
token file required by the native client), are never printed, and all temporary
state and processes are torn down in ``finally``.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
from pathlib import Path
import queue
import re
import shutil
import site
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Callable, Iterable, Mapping, Sequence

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
SERVICE_SCRIPT = ROOT / "scripts" / "ozma_media_service.py"
NATIVE_BINARY = ROOT / "ozma-media-native" / "target" / "release" / "ozma-media-native"
DESKTOP_ROOT = ROOT / "ozma-media-desktop"

FIXTURE_TITLE = "Media Handoff Fixture"
MEDIA_DURATION_SECONDS = 45
MEDIA_WIDTH = 640
MEDIA_HEIGHT = 360
SEEK_TARGET_SECONDS = 12.0
TRANSPORT_SECTION = 'section[aria-labelledby="media-playback-owner-heading"]'
LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})

_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class QualificationError(RuntimeError):
    """Safe qualification failure (messages are run through redaction)."""


# ---------------------------------------------------------------------------
# Pure helpers (unit-tested without launching a browser, service, or mpv)
# ---------------------------------------------------------------------------


def redact_secrets(text: str, secrets: Iterable[str | None]) -> str:
    """Remove every known non-empty secret from diagnostic text."""
    result = str(text)
    for secret in sorted({s for s in secrets if isinstance(s, str) and s}, key=len, reverse=True):
        result = result.replace(secret, "<redacted>")
    return result


def parse_equals_fields(line: str) -> dict[str, str]:
    """Parse ``key=value`` tokens printed by the native CLI."""
    return {
        match.group(1): match.group(2)
        for match in re.finditer(r"([A-Za-z_][A-Za-z0-9_]*)=([^\s]+)", line)
    }


def parse_colon_fields(line: str) -> dict[str, str]:
    """Parse ``key: value`` tokens printed by the native CLI."""
    return {
        match.group(1): match.group(2)
        for match in re.finditer(r"(?:^|\s)([a-z_][a-z0-9_]*):\s*([^\s]+)", line)
    }


def assert_loopback_origin(origin: str) -> None:
    """Refuse anything except a plain loopback HTTP origin."""
    parsed = urllib.parse.urlsplit(origin)
    if (
        parsed.scheme != "http"
        or parsed.hostname not in LOOPBACK_HOSTS
        or parsed.username is not None
        or parsed.password is not None
        or parsed.path not in {"", "/"}
        or parsed.query
        or parsed.fragment
    ):
        raise QualificationError("qualification only permits a plain loopback HTTP origin")


def build_native_command(
    native_bin: str | Path,
    *,
    origin: str,
    token_file: str | Path,
    state_dir: str | Path,
    mpv: str = "mpv",
) -> list[str]:
    """Build the native CLI argv; only a token-file path is passed, never a secret."""
    return [
        str(native_bin),
        "--base-url", origin,
        "--token-file", str(token_file),
        "--state-dir", str(state_dir),
        "--destination", "local",
        "--mpv", mpv,
        "--headless",
        "repl",
    ]


def clean_child_env() -> dict[str, str]:
    """Minimal local environment without ambient OZMA overrides or proxy variables."""
    names = ("PATH", "LANG", "LC_ALL", "LC_CTYPE", "TZ", "HOME", "USER", "LOGNAME")
    return {name: os.environ[name] for name in names if name in os.environ}


def assert_handoff_invariants(
    *,
    browser_session_id: str,
    native_session_id: str,
    old_lease_released: Mapping[str, Any],
    native_active: Mapping[str, Any],
    old_lease_after_native: Mapping[str, Any],
    old_credential_event_status: int,
    old_token_on_new_status: int,
) -> None:
    """Assert explicit release ordering and that the prior credential is inert."""
    if not browser_session_id or not native_session_id or browser_session_id == native_session_id:
        raise QualificationError("handoff did not allocate two distinct lease sessions")
    for label, payload in (
        ("old_lease_released", old_lease_released),
        ("native_active", native_active),
        ("old_lease_after_native", old_lease_after_native),
    ):
        if "lease_token" in payload:
            raise QualificationError(f"{label} exposed a lease token")
    if (
        old_lease_released.get("session_id") != browser_session_id
        or old_lease_released.get("state") != "closed"
        or old_lease_released.get("active") is not False
    ):
        raise QualificationError("browser lease was not explicitly closed before handoff")
    old_generation = old_lease_released.get("generation")
    new_generation = native_active.get("generation")
    if (
        type(old_generation) is not int
        or type(new_generation) is not int
        or new_generation <= old_generation
    ):
        raise QualificationError(
            "native lease generation did not advance past the released browser lease"
        )
    if (
        native_active.get("session_id") != native_session_id
        or native_active.get("state") != "playing"
        or native_active.get("active") is not True
    ):
        raise QualificationError("native lease was not the next active writer")
    if (
        old_lease_after_native.get("session_id") != browser_session_id
        or old_lease_after_native.get("state") != "closed"
        or old_lease_after_native.get("active") is not False
    ):
        raise QualificationError("closed browser lease changed after native takeover")
    if old_credential_event_status != 409:
        raise QualificationError(
            "closed browser lease credential was not rejected as terminal/conflicting"
        )
    if old_token_on_new_status != 403:
        raise QualificationError(
            "previous browser lease credential was not rejected by the new native lease"
        )


def assert_lease_expiry_evidence(
    *,
    no_heartbeat_active_before_ttl: bool,
    no_heartbeat_expired_at_seconds: float,
    heartbeat_offsets: Sequence[float],
    heartbeat_active_at_seconds: float,
    heartbeat_sequences: Sequence[int],
) -> None:
    """Assert a ~60 s lease expiry and renewal by multiple heartbeats."""
    if not no_heartbeat_active_before_ttl:
        raise QualificationError("lease expired before the expected 60-second window")
    if not 59.0 <= no_heartbeat_expired_at_seconds <= 65.0:
        raise QualificationError(
            f"lease expiry was outside the expected ~60s window: "
            f"{no_heartbeat_expired_at_seconds:.2f}s"
        )
    if len(heartbeat_offsets) < 2:
        raise QualificationError("lease was not renewed by multiple heartbeats")
    if any(offset <= 0 or offset >= heartbeat_active_at_seconds for offset in heartbeat_offsets):
        raise QualificationError("heartbeat schedule was not before the post-TTL observation")
    if heartbeat_active_at_seconds <= 60.0:
        raise QualificationError("renewed lease was not observed active past the original TTL")
    sequences = list(heartbeat_sequences)
    if len(sequences) < 2 or sequences != sorted(set(sequences)):
        raise QualificationError("heartbeat sequences were not strictly increasing")


# ---------------------------------------------------------------------------
# Local service / media setup and teardown
# ---------------------------------------------------------------------------


def _probe_service_python(python: str, empty_home: Path) -> bool:
    try:
        result = subprocess.run(
            [python, "-c", "import httpx, fastapi, uvicorn"],
            env={
                "HOME": str(empty_home),
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "LANG": "C.UTF-8",
            },
            capture_output=True,
            text=True,
            timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return result.returncode == 0


def resolve_service_python(workdir: Path) -> str:
    """Find or create a local interpreter whose packages survive isolated HOME."""
    probe_home = workdir / "probe-home"
    probe_home.mkdir(mode=0o700, exist_ok=True)
    explicit = os.environ.get("OZMA_HANDOFF_SERVICE_PYTHON")
    candidates = [explicit] if explicit else []
    candidates += [sys.executable, shutil.which("python3") or ""]
    for candidate in candidates:
        if candidate and _probe_service_python(candidate, probe_home):
            return candidate
    venv_dir = workdir / "service-venv"
    subprocess.run(
        [sys.executable, "-m", "venv", "--system-site-packages", str(venv_dir)],
        check=True,
        capture_output=True,
        text=True,
        timeout=60,
        env=clean_child_env(),
    )
    venv_python = str(venv_dir / "bin" / "python")
    user_site = site.getusersitepackages()
    if user_site and Path(user_site).is_dir():
        site_dir = subprocess.run(
            [venv_python, "-c", "import site; print(site.getsitepackages()[0])"],
            check=True,
            capture_output=True,
            text=True,
            timeout=30,
            env=clean_child_env(),
        ).stdout.strip()
        (Path(site_dir) / "user-site.pth").write_text(user_site + "\n", encoding="utf-8")
    if not _probe_service_python(venv_python, probe_home):
        raise QualificationError(
            "no local Python interpreter with httpx/fastapi/uvicorn is available for the service"
        )
    return venv_python


def _free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def run_service_command(
    python: str, args: list[str], root: Path, *, timeout: float = 120.0,
) -> dict[str, Any]:
    completed = subprocess.run(
        [python, str(SERVICE_SCRIPT), *args, "--root", str(root)],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=timeout,
        env=clean_child_env(),
    )
    output = completed.stdout.strip() or completed.stderr.strip() or "{}"
    try:
        payload = json.loads(output)
    except ValueError as exc:
        raise QualificationError(
            f"service {args[0]} returned non-JSON output (exit {completed.returncode})"
        ) from exc
    if completed.returncode != 0 or not isinstance(payload, dict) or not payload.get("ok"):
        safe = redact_secrets((completed.stdout + completed.stderr)[-1000:], [])
        raise QualificationError(
            f"service {args[0]} failed (exit {completed.returncode}): {safe}"
        )
    return payload


def read_private_env(path: Path) -> dict[str, str]:
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise QualificationError("service environment file is not a regular file")
    if stat.S_IMODE(info.st_mode) & 0o077:
        raise QualificationError("service environment file is not private")
    entries: dict[str, str] = {}
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[7:].strip()
        if "=" not in line:
            continue
        key, value = line.split("=", 1)
        entries[key.strip()] = value.strip()
    return entries


def generate_synthetic_media(media_dir: Path, ffmpeg: str, ffprobe: str) -> tuple[Path, float]:
    media_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    source = media_dir / f"{FIXTURE_TITLE}.mp4"
    subprocess.run(
        [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin",
            "-f", "lavfi", "-i", f"testsrc2=size={MEDIA_WIDTH}x{MEDIA_HEIGHT}:rate=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", str(MEDIA_DURATION_SECONDS), "-map", "0:v:0", "-map", "1:a:0",
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "24",
            "-pix_fmt", "yuv420p", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-colorspace", "bt709", "-color_range", "tv",
            "-c:a", "aac", "-b:a", "64k", "-movflags", "+faststart",
            "-y", str(source),
        ],
        check=True,
        capture_output=True,
        text=True,
        timeout=90,
        env=clean_child_env(),
    )
    source.chmod(0o600)
    probe = json.loads(subprocess.run(
        [
            ffprobe, "-v", "error", "-show_entries",
            "stream=codec_type,codec_name,width,height:format=duration",
            "-of", "json", str(source),
        ],
        check=True,
        capture_output=True,
        text=True,
        timeout=30,
        env=clean_child_env(),
    ).stdout)
    video = next(
        (s for s in probe.get("streams", []) if s.get("codec_type") == "video"), None,
    )
    duration = float(probe.get("format", {}).get("duration", 0))
    if (
        video is None
        or video.get("codec_name") != "h264"
        or int(video.get("width", 0)) != MEDIA_WIDTH
        or int(video.get("height", 0)) != MEDIA_HEIGHT
        or duration < MEDIA_DURATION_SECONDS - 1.0
    ):
        raise QualificationError("synthetic media did not have the expected long H.264 shape")
    return source, duration


# ---------------------------------------------------------------------------
# Controller API helpers
# ---------------------------------------------------------------------------


def api_request(
    origin: str,
    method: str,
    path: str,
    *,
    token: str | None = None,
    body: object | None = None,
    timeout: float = 20.0,
) -> tuple[int, dict[str, str], object]:
    assert_loopback_origin(origin)
    headers: dict[str, str] = {}
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(origin + path, data=data, headers=headers, method=method)
    try:
        with _OPENER.open(request, timeout=timeout) as response:
            raw = response.read()
            status = response.status
            response_headers = {key.lower(): value for key, value in response.headers.items()}
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = exc.code
        response_headers = {key.lower(): value for key, value in exc.headers.items()}
    except Exception as exc:  # noqa: BLE001 - never include request headers/secrets
        return 0, {}, {"error": type(exc).__name__}
    try:
        parsed: object = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        parsed = raw.decode("utf-8", errors="replace")
    return status, response_headers, parsed


def wait_for_observed_state(
    origin: str,
    token: str,
    session_id: str,
    predicate: Callable[[dict[str, Any]], bool],
    *,
    timeout: float = 8.0,
    description: str = "playback observation",
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    last: dict[str, Any] | None = None
    query = urllib.parse.quote(session_id, safe="")
    while time.monotonic() < deadline:
        status, _headers, payload = api_request(
            origin, "GET", f"/api/v1/media/playback?session_id={query}", token=token,
        )
        if status == 200 and isinstance(payload, dict):
            if "lease_token" in payload:
                raise QualificationError("GET /api/v1/media/playback exposed a lease token")
            last = payload
            if predicate(payload):
                return payload
        time.sleep(0.1)
    safe_last = None
    if last is not None:
        safe_last = {
            key: last.get(key)
            for key in ("session_id", "state", "generation", "sequence", "position_ms", "active", "expired")
        }
    raise QualificationError(f"controller did not observe expected {description}; last={safe_last}")


def get_playback_progress(
    origin: str, token: str, offer: Mapping[str, Any],
) -> dict[str, Any] | None:
    query = urllib.parse.urlencode({
        "work_id": offer["work_id"],
        "edition_id": offer["edition_id"],
        "provider_item_id": offer["provider_item_id"],
    })
    status, _headers, payload = api_request(
        origin, "GET", f"/api/v1/media/progress?{query}", token=token,
    )
    if status != 200 or not isinstance(payload, dict):
        raise QualificationError(f"GET /api/v1/media/progress failed with HTTP {status}")
    progress = payload.get("progress")
    return progress if isinstance(progress, dict) else None


def post_playback_event(
    origin: str,
    token: str,
    session_id: str,
    generation: int,
    lease_token: str,
    sequence: int,
    event: str,
    position_ms: int = 0,
) -> tuple[int, object]:
    status, _headers, payload = api_request(
        origin,
        "POST",
        "/api/v1/media/playback/event",
        token=token,
        body={
            "session_id": session_id,
            "generation": generation,
            "lease_token": lease_token,
            "sequence": sequence,
            "event": event,
            "position_ms": position_ms,
        },
    )
    if isinstance(payload, dict) and "lease_token" in payload:
        raise QualificationError("playback/event response exposed a lease token")
    return status, payload


# ---------------------------------------------------------------------------
# Playwright real-UI helpers
# ---------------------------------------------------------------------------


def ensure_playwright():
    try:
        from playwright.sync_api import sync_playwright  # noqa: PLC0415
        return sync_playwright
    except ImportError:
        if os.environ.get("OZMA_HANDOFF_REEXEC") != "1":
            current = Path(sys.executable).resolve()
            candidates = [shutil.which("python3"), "/usr/bin/python3"]
            for candidate in candidates:
                if not candidate:
                    continue
                if Path(candidate).resolve() == current:
                    continue
                probe = subprocess.run(
                    [candidate, "-c", "import playwright.sync_api, fastapi, uvicorn"],
                    capture_output=True, text=True, timeout=20,
                )
                if probe.returncode == 0:
                    os.environ["OZMA_HANDOFF_REEXEC"] = "1"
                    os.execv(candidate, [candidate, str(Path(__file__).resolve()), *sys.argv[1:]])
        raise QualificationError("Python Playwright with a Chromium browser is required")


def create_observations() -> dict[str, list]:
    return {
        "wasm": [],
        "open_requests": [],
        "open_sessions": [],
        "event_requests": [],
        "event_responses": [],
        "progress_posts": [],
        "content_requests": [],
        "page_errors": [],
    }


def attach_browser_observers(
    page, observations: dict[str, list], holder: dict[str, Any],
) -> None:
    def on_request(request) -> None:
        path = urllib.parse.urlsplit(request.url).path
        if path == "/api/v1/media/playback/open" and request.method == "POST":
            try:
                data = request.post_data_json
            except Exception:  # noqa: BLE001
                data = None
            if isinstance(data, dict):
                observations["open_requests"].append({
                    "offer_id": data.get("offer_id"),
                    "owner_id": data.get("owner_id"),
                    "encoder_id": data.get("encoder_id"),
                    "destination_id": data.get("destination_id"),
                    "at": time.monotonic(),
                })
        if path == "/api/v1/media/playback/event" and request.method == "POST":
            try:
                data = request.post_data_json
            except Exception:  # noqa: BLE001
                data = None
            if isinstance(data, dict):
                observations["event_requests"].append({
                    key: data.get(key)
                    for key in ("session_id", "generation", "sequence", "event", "position_ms")
                })

    def on_response(response) -> None:
        path = urllib.parse.urlsplit(response.url).path
        request = response.request
        if path.endswith(".wasm"):
            observations["wasm"].append({
                "path": path,
                "status": response.status,
                "content_type": response.headers.get("content-type", ""),
            })
        if path == "/api/v1/media/playback/open" and request.method == "POST":
            entry: dict[str, Any] = {"status": response.status}
            if response.status == 200:
                try:
                    payload = response.json()
                except Exception:  # noqa: BLE001
                    payload = {}
                if isinstance(payload, dict):
                    holder["session_id"] = payload.get("session_id")
                    holder["generation"] = payload.get("generation")
                    holder["lease_token"] = payload.get("lease_token")
                    sink = holder.get("secret_sink")
                    if (
                        isinstance(sink, list)
                        and isinstance(holder["lease_token"], str)
                        and holder["lease_token"]
                    ):
                        sink.append(holder["lease_token"])
                    entry["session_id"] = holder["session_id"]
                    entry["generation"] = holder["generation"]
            observations["open_sessions"].append(entry)
        if path == "/api/v1/media/playback/event" and request.method == "POST":
            try:
                data = request.post_data_json
            except Exception:  # noqa: BLE001
                data = None
            entry: dict[str, Any] = {"status": response.status}
            if isinstance(data, dict):
                for key in ("session_id", "generation", "sequence", "event", "position_ms"):
                    entry[key] = data.get(key)
            if response.status == 200:
                try:
                    body = response.json()
                except Exception:  # noqa: BLE001
                    body = {}
                if isinstance(body, dict):
                    entry["state"] = body.get("state")
            observations["event_responses"].append(entry)
        if path == "/api/v1/media/progress" and request.method == "POST":
            try:
                data = request.post_data_json
            except Exception:  # noqa: BLE001
                data = None
            entry = {"status": response.status}
            if isinstance(data, dict):
                entry["position_ms"] = data.get("position_ms")
                entry["duration_ms"] = data.get("duration_ms")
                entry["identity"] = "session_id" if data.get("session_id") else (
                    "offer_id" if data.get("offer_id") else None
                )
            observations["progress_posts"].append(entry)
        if (
            path.startswith("/api/v1/media/offers/")
            and path.endswith("/content")
            and request.method == "GET"
        ):
            observations["content_requests"].append({
                "path": path,
                "range": request.headers.get("range"),
                "status": response.status,
                "content_range": response.headers.get("content-range"),
            })

    page.on("request", on_request)
    page.on("response", on_response)
    page.on("pageerror", lambda error: observations["page_errors"].append(str(error)))


def block_non_loopback(page) -> None:
    def handler(route) -> None:
        parsed = urllib.parse.urlsplit(route.request.url)
        if (
            parsed.scheme in {"http", "https"}
            and parsed.hostname not in LOOPBACK_HOSTS
        ):
            route.abort()
            return
        route.continue_()

    page.route("**/*", handler)


def chromium_executable_candidates() -> list[Path]:
    cache = Path.home() / ".cache" / "ms-playwright"
    candidates = sorted(cache.glob("chromium-*/chrome-linux64/chrome"), reverse=True)
    candidates += sorted(cache.glob("chromium-*/chrome-linux/chrome"), reverse=True)
    return candidates


def open_browser_media_page(
    playwright,
    origin: str,
    username: str,
    password: str,
    *,
    secret_sink: list[str | None] | None = None,
):
    candidates = chromium_executable_candidates()
    launch_kwargs: dict[str, Any] = {
        "headless": True,
        "args": [
            "--no-sandbox",
            "--disable-gpu",
            "--autoplay-policy=no-user-gesture-required",
            "--mute-audio",
        ],
    }
    if candidates:
        launch_kwargs["executable_path"] = str(candidates[0])
    browser = playwright.chromium.launch(**launch_kwargs)
    context = browser.new_context(viewport={"width": 1280, "height": 900})
    page = context.new_page()
    page.set_default_timeout(15_000)
    block_non_loopback(page)
    observations = create_observations()
    holder: dict[str, Any] = {}
    if secret_sink is not None:
        holder["secret_sink"] = secret_sink
    attach_browser_observers(page, observations, holder)
    try:
        page.goto(origin + "/ui/login", wait_until="domcontentloaded")
        page.get_by_label("Username (optional)").fill(username)
        page.get_by_label("Password").fill(password)
        page.get_by_role("button", name="Sign in").click()
        page.wait_for_url(re.compile(r"/ui(?:$|/(?!login).*)"), timeout=12_000)
        page.get_by_role("link", name="Media").first.click(timeout=10_000)
        page.wait_for_url(re.compile(r"/ui/media(?:$|[/?#])"), timeout=10_000)
        page.locator("#media-query").wait_for(state="visible", timeout=10_000)
        wait_for_core_ready(page)
    except BaseException:
        try:
            context.close()
        finally:
            browser.close()
        raise
    return browser, context, page, observations, holder


def wait_for_core_ready(page, *, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    section = page.locator(TRANSPORT_SECTION)
    while time.monotonic() < deadline:
        if section.count() > 0:
            try:
                if "Core: Rust WASM" in section.first.inner_text():
                    return
            except Exception:  # noqa: BLE001
                pass
        page.wait_for_timeout(100)
    raise QualificationError("Media page did not report the Rust WASM playback core ready")


def find_button(page, pattern: str):
    locator = page.get_by_role("button", name=re.compile(pattern, re.I))
    try:
        count = locator.count()
    except Exception:  # noqa: BLE001
        return None
    for index in range(count):
        candidate = locator.nth(index)
        try:
            if candidate.is_visible() and candidate.is_enabled():
                return candidate
        except Exception:  # noqa: BLE001
            continue
    return None


def wait_button(page, pattern: str, *, timeout: float = 12.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        button = find_button(page, pattern)
        if button is not None:
            return button
        page.wait_for_timeout(100)
    raise QualificationError(f"visible enabled button matching {pattern!r} did not appear")


def wait_transport_button(page, name: str, *, timeout: float = 10.0):
    section = page.locator(TRANSPORT_SECTION)
    if section.count() == 0:
        raise QualificationError("Media page did not expose the Playback owner section")
    button = section.get_by_role("button", name=name, exact=True)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if button.count() > 0:
            candidate = button.first
            try:
                if candidate.is_visible() and candidate.is_enabled():
                    return candidate
            except Exception:  # noqa: BLE001
                pass
        page.wait_for_timeout(100)
    raise QualificationError(f"visible transport control {name!r} did not become enabled")


def click_transport_button(page, name: str, *, timeout: float = 10.0) -> None:
    wait_transport_button(page, name, timeout=timeout).click()


def set_visible_seek_control(page, target_seconds: float, *, timeout: float = 10.0) -> None:
    section = page.locator(TRANSPORT_SECTION)
    range_input = section.get_by_label("Seek position", exact=True)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if range_input.count() > 0:
            candidate = range_input.first
            try:
                if candidate.is_visible() and candidate.is_enabled():
                    break
            except Exception:  # noqa: BLE001
                pass
        page.wait_for_timeout(100)
    else:
        raise QualificationError("visible Seek position control did not become enabled")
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
        except Exception:  # noqa: BLE001
            current_value = -1.0
        if abs(current_value - target_seconds) <= 0.25:
            return
        page.wait_for_timeout(50)
    raise QualificationError("visible Seek position control did not accept the requested seek position")


def video_state(page) -> dict[str, Any] | None:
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


def wait_playing_video(
    page, *, timeout: float = 20.0, width: int = MEDIA_WIDTH, height: int = MEDIA_HEIGHT,
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        state = video_state(page)
        if (
            state is not None
            and state.get("readyState", 0) >= 2
            and not state.get("paused")
            and state.get("error") is None
            and state.get("videoWidth") == width
            and state.get("videoHeight") == height
        ):
            return state
        page.wait_for_timeout(100)
    raise QualificationError(f"browser video did not enter playing state at {width}x{height}: {video_state(page)}")


def wait_video_advance(page, from_seconds: float, *, delta: float = 0.8, timeout: float = 12.0) -> dict[str, Any]:
    page.wait_for_function(
        """args => {
          const video = document.querySelector('video');
          return video && !video.paused && video.currentTime >= args.from + args.delta;
        }""",
        arg={"from": from_seconds, "delta": delta},
        timeout=int(timeout * 1000),
    )
    state = video_state(page)
    if state is None or state["currentTime"] <= from_seconds + delta * 0.75:
        raise QualificationError("browser video did not advance")
    return state


def wait_for_browser_open(
    page,
    observations: dict[str, list],
    holder: dict[str, Any],
    *,
    start_index: int,
    timeout: float = 30.0,
) -> tuple[dict[str, Any], dict[str, Any]]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        sessions = observations["open_sessions"][start_index:]
        failed = [entry for entry in sessions if entry.get("status") != 200]
        if failed:
            raise QualificationError(
                "browser playback open was denied: "
                f"{[{k: v for k, v in entry.items()} for entry in failed]}"
            )
        ok = [
            entry for entry in sessions
            if entry.get("status") == 200 and isinstance(entry.get("session_id"), str)
        ]
        if ok:
            entry = ok[-1]
            lease_token = holder.get("lease_token")
            if not isinstance(lease_token, str) or not lease_token:
                raise QualificationError("browser playback open did not return a usable lease")
            if not observations["open_requests"]:
                raise QualificationError("browser playback open request was not observable")
            return entry, observations["open_requests"][-1]
        page.wait_for_timeout(100)
    raise QualificationError("browser did not POST /api/v1/media/playback/open while starting playback")


def wait_for_browser_event(
    page,
    observations: Mapping[str, list],
    event: str,
    *,
    minimum_index: int = 0,
    timeout: float = 5.0,
) -> dict[str, Any]:
    """Wait for the Playwright response observer to record one accepted event."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for entry in observations["event_responses"][minimum_index:]:
            if entry.get("event") == event and entry.get("status") == 200:
                return entry
        page.wait_for_timeout(50)
    summary = [
        {key: entry.get(key) for key in ("event", "sequence", "status", "position_ms")}
        for entry in observations["event_responses"][minimum_index:]
    ]
    raise QualificationError(
        f"browser response observer did not record an accepted {event!r} playback event: {summary}"
    )


def search_and_select_fixture(page, title: str) -> None:
    search = page.locator("#media-query")
    search.fill(title)
    page.get_by_role("button", name="Search catalog", exact=True).click()
    item_title = page.get_by_text(title, exact=True).first
    try:
        item_title.wait_for(timeout=12_000)
    except Exception as exc:
        body = page.locator("body").inner_text()[:500]
        raise QualificationError(
            f"Media page did not show fixture {title!r}: {body!r}"
        ) from exc
    container = item_title.locator("xpath=ancestor::li[1]")
    if container.count() == 0:
        raise QualificationError("catalog fixture result was not in a visible list item")
    play_button = container.get_by_role("button", name="Play", exact=True).first
    play_button.wait_for(timeout=5_000)
    play_button.click()
    wait_button(page, r"^(Start playback|Replay with new lease)$", timeout=15)


def check_lease_secret_not_exposed(page, lease_token: str | None) -> None:
    if not lease_token:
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
        lease_token,
    )
    if leaked:
        raise QualificationError("playback lease secret was exposed in page DOM, URL, or browser storage")


def wait_for_progress_post(
    page,
    origin: str,
    token: str,
    offer: Mapping[str, Any],
    observations: dict[str, list],
    target_ms: int,
    *,
    minimum_post_index: int,
    timeout: float = 12.0,
) -> tuple[dict[str, Any], dict[str, Any]]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        accepted = [
            entry for entry in observations["progress_posts"][minimum_post_index:]
            if entry.get("status") == 200
            and entry.get("position_ms") is not None
            and abs(int(entry["position_ms"]) - target_ms) <= 3000
        ]
        if accepted:
            stored = get_playback_progress(origin, token, offer)
            if stored is not None and abs(int(stored.get("position_ms", 0)) - target_ms) <= 3000:
                return stored, accepted[-1]
        page.wait_for_timeout(100)
    raise QualificationError(
        "browser did not save matching progress through /api/v1/media/progress: "
        f"{observations['progress_posts'][minimum_post_index:]}"
    )


def stop_browser_playback(
    page, origin: str, token: str, session_id: str, observations: dict[str, list],
) -> dict[str, Any]:
    before = sum(
        1 for entry in observations["event_responses"]
        if entry.get("event") == "closed" and entry.get("status") == 200
    )
    click_transport_button(page, "Stop")
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        closed = [
            entry for entry in observations["event_responses"]
            if entry.get("event") == "closed" and entry.get("status") == 200
        ]
        if len(closed) > before:
            break
        page.wait_for_timeout(100)
    else:
        raise QualificationError("browser Stop did not confirm a closed playback lease event")
    closed_state = wait_for_observed_state(
        origin, token, session_id,
        lambda body: body.get("state") == "closed" and body.get("active") is False,
        timeout=8, description="closed browser lease",
    )
    stopped_video = video_state(page)
    if stopped_video is None or not stopped_video.get("paused"):
        raise QualificationError("browser video remained active after explicit Stop release")
    return closed_state


# ---------------------------------------------------------------------------
# Browser flows
# ---------------------------------------------------------------------------


def qualify_browser_forward(
    playwright,
    origin: str,
    username: str,
    password: str,
    viewer_token: str,
    offer: Mapping[str, Any],
    *,
    secret_sink: list[str | None] | None = None,
) -> dict[str, Any]:
    browser, context, page, observations, holder = open_browser_media_page(
        playwright, origin, username, password, secret_sink=secret_sink,
    )
    try:
        search_and_select_fixture(page, FIXTURE_TITLE)
        start_index = len(observations["open_sessions"])
        wait_button(page, r"^Start playback$", timeout=10).click()
        open_entry, open_request = wait_for_browser_open(
            page, observations, holder, start_index=start_index,
        )
        session_id = open_entry["session_id"]
        generation = open_entry["generation"]
        if (
            open_request.get("offer_id") != offer["offer_id"]
            or open_request.get("encoder_id") != "direct"
            or open_request.get("destination_id") != "default"
        ):
            raise QualificationError(
                "browser lease did not bind the direct offer/default destination: "
                f"{open_request}"
            )
        if not any(
            item.get("path") == "/ui/media-intent.wasm" and item.get("status") == 200
            for item in observations["wasm"]
        ):
            raise QualificationError("Media page did not load /ui/media-intent.wasm with HTTP 200")
        start_state = wait_playing_video(page, timeout=25)
        advanced_state = wait_video_advance(page, start_state["currentTime"], delta=0.8, timeout=15)
        playing_observed = wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: body.get("state") == "playing",
            timeout=8, description="browser playing state",
        )

        # Same-owner writer conflict and invalid lease token are denied while
        # the browser lease is live, without changing or stealing the session.
        conflict_status, _headers, conflict_payload = api_request(
            origin, "POST", "/api/v1/media/playback/open", token=viewer_token,
            body={
                "offer_id": offer["offer_id"],
                "owner_id": open_request["owner_id"],
                "encoder_id": "direct",
                "destination_id": "default",
            },
        )
        if conflict_status != 409:
            raise QualificationError(
                f"same-owner conflicting writer was not denied with HTTP 409: HTTP {conflict_status}"
            )
        if isinstance(conflict_payload, dict) and "lease_token" in conflict_payload:
            raise QualificationError("conflict response exposed a lease token")
        before_state = wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: body.get("session_id") == session_id,
            timeout=5, description="unchanged browser lease after conflict",
        )
        invalid_status, _payload = post_playback_event(
            origin, viewer_token, session_id, generation,
            "handoff-invalid-lease-token", int(before_state.get("sequence", 0)) + 1,
            "heartbeat", 0,
        )
        if invalid_status != 403:
            raise QualificationError(
                f"invalid lease token while browser lease was active returned HTTP {invalid_status}"
            )
        after_denial = wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: body.get("session_id") == session_id,
            timeout=5, description="unchanged browser lease after invalid token",
        )
        if (
            after_denial.get("sequence") != before_state.get("sequence")
            or after_denial.get("state") != before_state.get("state")
        ):
            raise QualificationError("denied conflict/stale-token request changed browser lease state")

        # Pause through the visible transport control.
        click_transport_button(page, "Pause")
        page.wait_for_function("() => document.querySelector('video')?.paused === true", timeout=6_000)
        paused_time_a = video_state(page)["currentTime"]
        page.wait_for_timeout(600)
        paused_time_b = video_state(page)["currentTime"]
        if abs(paused_time_b - paused_time_a) > 0.25:
            raise QualificationError("browser video did not stay paused")
        paused_observed = wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: body.get("state") == "paused"
            and abs(int(body.get("position_ms", 0)) - paused_time_b * 1000) <= 2500,
            timeout=8, description="browser paused observation",
        )

        # Seek while paused, then resume and advance through visible controls.
        seek_event_index = len(observations["event_responses"])
        set_visible_seek_control(page, SEEK_TARGET_SECONDS)
        click_transport_button(page, "Seek")
        page.wait_for_function(
            """target => {
              const video = document.querySelector('video');
              return video && video.readyState >= 2
                && Math.abs(video.currentTime - target) <= 0.75;
            }""",
            arg=SEEK_TARGET_SECONDS, timeout=10_000,
        )
        page.wait_for_timeout(200)
        seek_state = video_state(page)
        if abs(seek_state["currentTime"] - SEEK_TARGET_SECONDS) > 0.75:
            raise QualificationError("browser visible seek did not land near target")
        seek_observed = wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: abs(int(body.get("position_ms", 0)) - SEEK_TARGET_SECONDS * 1000) <= 2500,
            timeout=8, description="browser seeked position",
        )
        wait_for_browser_event(
            page, observations, "seeked", minimum_index=seek_event_index, timeout=5,
        )

        click_transport_button(page, "Play")
        page.wait_for_function(
            "() => { const v = document.querySelector('video'); return v && !v.paused; }",
            timeout=8_000,
        )
        resumed_from = video_state(page)["currentTime"]
        resumed_state = wait_video_advance(page, resumed_from, delta=0.8, timeout=12)
        wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: body.get("state") == "playing"
            and int(body.get("position_ms", 0)) >= int(resumed_from * 1000) - 500,
            timeout=8, description="browser playing state after seek",
        )

        # Pause again, confirm saved progress through the browser's real POST.
        progress_min_index = len(observations["progress_posts"])
        click_transport_button(page, "Pause")
        page.wait_for_function("() => document.querySelector('video')?.paused === true", timeout=6_000)
        final_paused = video_state(page)
        final_paused_position = float(final_paused["currentTime"])
        stored_progress, progress_post = wait_for_progress_post(
            page, origin, viewer_token, offer, observations,
            int(final_paused_position * 1000),
            minimum_post_index=progress_min_index, timeout=12,
        )
        if not (11.0 <= final_paused_position <= 17.0):
            raise QualificationError(
                f"browser paused position was outside the seek/resume expectation: "
                f"{final_paused_position:.2f}s"
            )
        check_lease_secret_not_exposed(page, holder.get("lease_token"))
        if any(entry.get("lease_token") for entry in observations["event_responses"]):
            raise QualificationError("browser event observation retained a lease token")

        # Explicitly release the browser's old lease before any native takeover.
        closed_state = stop_browser_playback(
            page, origin, viewer_token, session_id, observations,
        )
        old_release_state = dict(closed_state)
        old_lease_token = holder.get("lease_token")
        if not isinstance(old_lease_token, str) or not old_lease_token:
            raise QualificationError("browser lease token was not captured for stale-credential checks")
        stored_after_stop = get_playback_progress(origin, viewer_token, offer)
        if stored_after_stop is None:
            raise QualificationError("browser progress disappeared after Stop")
        stale_status, _payload = post_playback_event(
            origin, viewer_token, session_id, generation, old_lease_token,
            int(closed_state.get("sequence", 0)) + 1, "playing", 0,
        )
        if stale_status != 409:
            raise QualificationError(
                f"released browser lease credential was not rejected as terminal: HTTP {stale_status}"
            )
        old_after_stale = wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: body.get("session_id") == session_id,
            timeout=5, description="closed browser lease after stale credential",
        )
        if (
            old_after_stale.get("state") != "closed"
            or old_after_stale.get("active") is not False
            or old_after_stale.get("sequence") != closed_state.get("sequence")
            or old_after_stale.get("position_ms") != closed_state.get("position_ms")
        ):
            raise QualificationError("released browser credential changed closed lease state")
        if observations["page_errors"]:
            raise QualificationError(
                f"Media page raised uncaught browser errors: {observations['page_errors']}"
            )
        if not any(entry.get("status") == 206 for entry in observations["content_requests"]):
            # Direct video may issue a 200 range or 206 depending on the seek;
            # require at least one successful content response instead of a
            # codec-specific range claim.
            if not any(
                entry.get("status") in {200, 206}
                for entry in observations["content_requests"]
                if entry.get("path", "").endswith("/content")
            ):
                raise QualificationError("browser did not receive direct media content")
        return {
            "session_id": session_id,
            "generation": generation,
            "owner_id": open_request["owner_id"],
            "lease_token": old_lease_token,
            "lease_sequence": closed_state.get("sequence"),
            "open_request": open_request,
            "start_seconds": start_state["currentTime"],
            "advanced_seconds": advanced_state["currentTime"],
            "paused_position_ms": paused_observed.get("position_ms"),
            "seek_position_ms": seek_observed.get("position_ms"),
            "resumed_seconds": resumed_state["currentTime"],
            "saved_progress": stored_progress,
            "stored_after_stop": stored_after_stop,
            "progress_post": progress_post,
            "old_lease_released": old_release_state,
            "old_lease_after_stale": old_after_stale,
            "stale_credential_status": stale_status,
            "event_count": len(observations["event_responses"]),
            "conflict_status": conflict_status,
            "invalid_active_token_status": invalid_status,
            "page_errors": list(observations["page_errors"]),
        }
    finally:
        try:
            context.close()
        finally:
            browser.close()


def qualify_browser_reverse(
    playwright,
    origin: str,
    username: str,
    password: str,
    viewer_token: str,
    offer: Mapping[str, Any],
    *,
    saved_position_ms: int,
    secret_sink: list[str | None] | None = None,
) -> dict[str, Any]:
    browser, context, page, observations, holder = open_browser_media_page(
        playwright, origin, username, password, secret_sink=secret_sink,
    )
    try:
        continue_section = page.locator(
            'section[aria-labelledby="media-continue-watching-heading"]'
        )
        continue_section.wait_for(state="visible", timeout=15_000)
        title = continue_section.get_by_text(FIXTURE_TITLE, exact=True).first
        try:
            title.wait_for(timeout=12_000)
        except Exception as exc:
            body = continue_section.inner_text()[:400]
            raise QualificationError(
                f"Continue Watching did not show native-saved fixture: {body!r}"
            ) from exc
        item = title.locator("xpath=ancestor::li[1]")
        resume_button = item.get_by_role("button", name="Resume", exact=True).first
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline:
            if resume_button.count() > 0 and resume_button.is_visible() and resume_button.is_enabled():
                break
            page.wait_for_timeout(100)
        else:
            raise QualificationError("Continue Watching Resume control was not enabled")
        resume_button.click()
        wait_button(page, r"^(Start playback|Replay with new lease)$", timeout=12).click()
        open_entry, open_request = wait_for_browser_open(
            page, observations, holder, start_index=0,
            timeout=25,
        )
        session_id = open_entry["session_id"]
        generation = open_entry["generation"]
        if (
            open_request.get("offer_id") != offer["offer_id"]
            or open_request.get("encoder_id") != "direct"
            or open_request.get("destination_id") != "default"
        ):
            raise QualificationError(
                "reverse browser lease did not bind the direct offer/default destination: "
                f"{open_request}"
            )
        playing_state = wait_playing_video(page, timeout=20)
        saved_seconds = saved_position_ms / 1000.0
        if not (saved_seconds - 1.5 <= playing_state["currentTime"] <= saved_seconds + 9.0):
            raise QualificationError(
                "reverse browser resume did not start near native-saved position: "
                f"saved={saved_seconds:.2f}s started={playing_state['currentTime']:.2f}s"
            )
        advanced_state = wait_video_advance(
            page, playing_state["currentTime"], delta=0.8, timeout=12,
        )
        observed = wait_for_observed_state(
            origin, viewer_token, session_id,
            lambda body: body.get("state") == "playing"
            and int(body.get("position_ms", 0)) >= saved_position_ms - 2000,
            timeout=10, description="reverse browser playing observation",
        )
        closed_state = stop_browser_playback(
            page, origin, viewer_token, session_id, observations,
        )
        if observations["page_errors"]:
            raise QualificationError(
                f"reverse Media page raised uncaught browser errors: {observations['page_errors']}"
            )
        return {
            "session_id": session_id,
            "generation": generation,
            "owner_id": open_request["owner_id"],
            "saved_position_ms": saved_position_ms,
            "start_seconds": playing_state["currentTime"],
            "advanced_seconds": advanced_state["currentTime"],
            "observed_position_ms": observed.get("position_ms"),
            "closed_state": closed_state,
            "open_request": open_request,
            "lease_token": holder.get("lease_token"),
        }
    finally:
        try:
            context.close()
        finally:
            browser.close()


# ---------------------------------------------------------------------------
# Native CLI (headless mpv) helpers
# ---------------------------------------------------------------------------


class NativeRepl:
    def __init__(self, command: Sequence[str], env: Mapping[str, str]) -> None:
        self.command = list(command)
        self.proc = subprocess.Popen(
            self.command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
            env=dict(env),
        )
        self.queue: queue.Queue[str | None] = queue.Queue()
        self.lines: list[str] = []
        self.cursor = 0
        self.closed = False
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self) -> None:
        assert self.proc.stdout is not None
        try:
            for line in self.proc.stdout:
                self.queue.put(line.rstrip("\r\n"))
        finally:
            self.queue.put(None)

    def send(self, line: str) -> None:
        if self.proc.poll() is not None or self.proc.stdin is None:
            raise QualificationError("native CLI is not running")
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def _append(self, timeout: float) -> None:
        try:
            item = self.queue.get(timeout=max(0.01, timeout))
        except queue.Empty as exc:
            raise QualificationError(
                f"native CLI timed out; output:\n{self.all_text()}"
            ) from exc
        if item is None:
            raise QualificationError(
                f"native CLI output closed unexpectedly; output:\n{self.all_text()}"
            )
        self.lines.append(item)

    def wait_for(
        self,
        predicate: Callable[[str], bool],
        *,
        timeout: float = 20.0,
        description: str = "expected output",
    ) -> str:
        deadline = time.monotonic() + timeout
        while True:
            while self.cursor < len(self.lines):
                line = self.lines[self.cursor]
                self.cursor += 1
                if predicate(line):
                    return line
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise QualificationError(
                    f"native CLI did not produce {description}; output:\n{self.all_text()}"
                )
            self._append(remaining)

    def wait_contains(self, needle: str, *, timeout: float = 20.0) -> str:
        return self.wait_for(
            lambda line: needle in line,
            timeout=timeout,
            description=repr(needle),
        )

    def wait_regex(self, pattern: str, *, timeout: float = 20.0) -> str:
        regex = re.compile(pattern)
        return self.wait_for(
            lambda line: regex.search(line) is not None,
            timeout=timeout,
            description=f"line matching {pattern!r}",
        )

    def all_text(self) -> str:
        return "\n".join(self.lines)

    def close(self, timeout: float = 8.0) -> None:
        if self.closed:
            return
        self.closed = True
        try:
            if self.proc.poll() is None and self.proc.stdin is not None:
                self.proc.stdin.write("quit\n")
                self.proc.stdin.flush()
        except (OSError, ValueError):
            pass
        try:
            if self.proc.stdin is not None:
                self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=4.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=4.0)
        self.reader.join(timeout=2.0)


def wait_native_advance(
    repl: NativeRepl,
    start_ms: int,
    *,
    delta_ms: int = 800,
    timeout: float = 12.0,
) -> tuple[int, int]:
    deadline = time.monotonic() + timeout
    last_position = start_ms
    while time.monotonic() < deadline:
        repl.send("wait 900")
        line = repl.wait_regex(r"^state: .* position_ms:", timeout=6.0)
        fields = parse_colon_fields(line)
        if fields.get("state") not in {"playing", "paused"}:
            raise QualificationError(f"native CLI did not remain active while waiting: {line}")
        last_position = int(fields.get("position_ms", "0"))
        if last_position >= start_ms + delta_ms:
            return last_position, int(fields.get("duration_ms", "0"))
    raise QualificationError(
        f"native mpv playback did not advance from {start_ms}ms; last={last_position}ms"
    )


def qualify_native_handoff(
    *,
    native_bin: Path,
    mpv: str,
    origin: str,
    token_file: Path,
    viewer_token: str,
    state_dir: Path,
    work_id: str,
    edition_id: str,
    offer_id: str,
    browser_result: Mapping[str, Any],
    saved_position_ms: int,
) -> dict[str, Any]:
    command = build_native_command(
        native_bin,
        origin=origin,
        token_file=token_file,
        state_dir=state_dir,
        mpv=mpv,
    )
    if any(secret in " ".join(command) for secret in (viewer_token, str(browser_result.get("lease_token") or ""))):
        raise QualificationError("native CLI argv contained a credential value")
    repl = NativeRepl(command, clean_child_env())
    try:
        repl.send(f"play {work_id} --edition {edition_id} --resume")
        selected = repl.wait_contains("selected offer_id=", timeout=20).strip()
        selected_fields = parse_equals_fields(selected)
        if (
            selected_fields.get("offer_id") != offer_id
            or selected_fields.get("work_id") != work_id
            or selected_fields.get("edition_id") != edition_id
        ):
            raise QualificationError(f"native exact-edition selection mismatch: {selected}")
        resume_line = repl.wait_contains("resume: position_ms=", timeout=20)
        resume_fields = parse_equals_fields(resume_line)
        if resume_fields.get("source") != "controller":
            raise QualificationError(f"native did not resume from controller progress: {resume_line}")
        resume_position_ms = int(resume_fields.get("position_ms", "0"))
        if abs(resume_position_ms - saved_position_ms) > 1500:
            raise QualificationError(
                "native resume position did not match browser-saved progress: "
                f"native={resume_position_ms}ms browser={saved_position_ms}ms"
            )
        playing_line = repl.wait_contains("playing offer_id=", timeout=30)
        playing_fields = parse_equals_fields(playing_line)
        if (
            playing_fields.get("offer_id") != offer_id
            or playing_fields.get("encoder_id") != "direct"
            or playing_fields.get("destination_id") != "local"
        ):
            raise QualificationError(f"native lease binding was unexpected: {playing_line}")
        native_session_id = playing_fields.get("lease_session", "")
        native_generation = int(playing_fields.get("lease_generation", "0"))
        if not native_session_id or native_generation < 1:
            raise QualificationError("native lease session/generation was missing")
        repl.wait_regex(r"^state: playing$", timeout=25)
        position_line = repl.wait_contains("position_ms:", timeout=10)
        initial_position_ms = int(parse_colon_fields(position_line).get("position_ms", "0"))
        media_line = repl.wait_contains("media: offer_id=", timeout=10)
        media_fields = parse_equals_fields(media_line)
        if (
            media_fields.get("offer_id") != offer_id
            or media_fields.get("work_id") != work_id
            or media_fields.get("edition_id") != edition_id
        ):
            raise QualificationError(f"native exact-edition playback mismatch: {media_line}")
        repl.wait_contains("lease:", timeout=10)
        native_observed = wait_for_observed_state(
            origin, viewer_token, native_session_id,
            lambda body: body.get("state") == "playing" and body.get("active") is True,
            timeout=10, description="native playing lease observation",
        )
        advanced_position_ms, duration_ms = wait_native_advance(
            repl, initial_position_ms, delta_ms=800, timeout=14,
        )
        if duration_ms < (MEDIA_DURATION_SECONDS - 2) * 1000:
            raise QualificationError(f"native mpv reported unexpected duration {duration_ms}ms")

        # A previous browser lease credential cannot alter the new native
        # session, and the old closed session remains closed.
        old_session_id = str(browser_result["session_id"])
        old_lease_token = str(browser_result["lease_token"])
        before_old_token = wait_for_observed_state(
            origin, viewer_token, native_session_id,
            lambda body: body.get("session_id") == native_session_id,
            timeout=5, description="native lease before stale token attempt",
        )
        old_token_on_new_status, _ = post_playback_event(
            origin, viewer_token, native_session_id, native_generation,
            old_lease_token, 1, "playing", 0,
        )
        if old_token_on_new_status != 403:
            raise QualificationError(
                "previous browser lease credential was not rejected by the native lease: "
                f"HTTP {old_token_on_new_status}"
            )
        after_old_token = wait_for_observed_state(
            origin, viewer_token, native_session_id,
            lambda body: body.get("session_id") == native_session_id,
            timeout=5, description="native lease after stale token attempt",
        )
        if (
            after_old_token.get("sequence") != before_old_token.get("sequence")
            or after_old_token.get("state") != before_old_token.get("state")
        ):
            raise QualificationError("previous browser lease credential changed native lease state")

        repl.send("stop")
        stopped_line = repl.wait_regex(r"^stopped position_ms:", timeout=15)
        stopped_fields = parse_colon_fields(stopped_line)
        if stopped_fields.get("state") != "closed" or stopped_fields.get("lease") != "closed":
            raise QualificationError(f"native stop did not close its lease: {stopped_line}")
        native_final_position_ms = int(stopped_fields.get("position_ms", "0"))
        native_closed = wait_for_observed_state(
            origin, viewer_token, native_session_id,
            lambda body: body.get("state") == "closed" and body.get("active") is False,
            timeout=8, description="native closed lease",
        )
        if native_closed.get("position_ms") != native_final_position_ms:
            # Position can differ by a rounding tick; require close agreement.
            if abs(int(native_closed.get("position_ms", 0)) - native_final_position_ms) > 500:
                raise QualificationError("native closed observation position mismatch")
        old_after_native = wait_for_observed_state(
            origin, viewer_token, old_session_id,
            lambda body: body.get("session_id") == old_session_id,
            timeout=5, description="previous browser lease after native playback",
        )
        assert_handoff_invariants(
            browser_session_id=old_session_id,
            native_session_id=native_session_id,
            old_lease_released=browser_result["old_lease_released"],
            native_active=native_observed,
            old_lease_after_native=old_after_native,
            old_credential_event_status=int(browser_result["stale_credential_status"]),
            old_token_on_new_status=old_token_on_new_status,
        )
        repl.send("quit")
        repl.close()
        if viewer_token in repl.all_text() or old_lease_token in repl.all_text():
            raise QualificationError("native CLI output contained a credential or lease token")
        for path in state_dir.rglob("*"):
            if path.is_file():
                content = path.read_text(encoding="utf-8", errors="ignore")
                if viewer_token in content or old_lease_token in content:
                    raise QualificationError("native local state contained a credential or lease token")
        return {
            "session_id": native_session_id,
            "generation": native_generation,
            "resume_position_ms": resume_position_ms,
            "initial_position_ms": initial_position_ms,
            "advanced_position_ms": advanced_position_ms,
            "duration_ms": duration_ms,
            "final_position_ms": native_final_position_ms,
            "native_observed": native_observed,
            "native_closed": native_closed,
            "old_lease_after_native": old_after_native,
            "old_token_on_new_status": old_token_on_new_status,
            "stopped_line": stopped_line,
            "output": repl.all_text(),
        }
    finally:
        repl.close()


def run_native_denied(
    *,
    native_bin: Path,
    mpv: str,
    origin: str,
    token_file: Path,
    state_dir: Path,
    work_id: str,
    edition_id: str,
) -> dict[str, Any]:
    command = build_native_command(
        native_bin,
        origin=origin,
        token_file=token_file,
        state_dir=state_dir,
        mpv=mpv,
    )
    command = [*command[:-1], "play", work_id, "--edition", edition_id, "--resume"]
    completed = subprocess.run(
        command,
        input="",
        capture_output=True,
        text=True,
        timeout=30,
        env=clean_child_env(),
    )
    output = (completed.stdout or "") + (completed.stderr or "")
    if "error:" not in output:
        raise QualificationError(
            "native CLI was not denied after grant revocation; output: "
            f"{output[-500:]}"
        )
    if "playing offer_id=" in output or "state: playing" in output:
        raise QualificationError("native CLI reported playback after grant revocation")
    return {"returncode": completed.returncode, "error_line": output.strip().splitlines()[-1] if output.strip() else ""}


# ---------------------------------------------------------------------------
# Lease expiry / heartbeat and revoked-grant probes
# ---------------------------------------------------------------------------


def sleep_until(when: float) -> None:
    while True:
        remaining = when - time.monotonic()
        if remaining <= 0:
            return
        time.sleep(min(0.25, remaining))


def qualify_lease_expiry(
    origin: str,
    viewer_token: str,
    offer_id: str,
) -> dict[str, Any]:
    def open_lease(owner_id: str) -> tuple[dict[str, Any], str]:
        status, _headers, payload = api_request(
            origin, "POST", "/api/v1/media/playback/open", token=viewer_token,
            body={
                "offer_id": offer_id,
                "owner_id": owner_id,
                "encoder_id": "direct",
                "destination_id": "local",
            },
        )
        if status != 200 or not isinstance(payload, dict):
            raise QualificationError(f"could not open expiry probe lease: HTTP {status}")
        token = payload.get("lease_token")
        if not isinstance(token, str) or not token:
            raise QualificationError("expiry probe open did not return a lease token")
        return payload, token

    no_hb, no_hb_token = open_lease("handoff-expiry-no-heartbeat")
    hb, hb_token = open_lease("handoff-expiry-heartbeat")
    t0 = time.monotonic()
    no_hb_sequence = 1
    hb_sequence = 1
    status, _ = post_playback_event(
        origin, viewer_token, no_hb["session_id"], no_hb["generation"],
        no_hb_token, no_hb_sequence, "playing", 1000,
    )
    if status != 200:
        raise QualificationError(f"no-heartbeat probe playing event failed: HTTP {status}")
    status, _ = post_playback_event(
        origin, viewer_token, hb["session_id"], hb["generation"],
        hb_token, hb_sequence, "playing", 1000,
    )
    if status != 200:
        raise QualificationError(f"heartbeat probe playing event failed: HTTP {status}")

    heartbeat_offsets: list[float] = []
    heartbeat_sequences: list[int] = []
    for offset in (20.0, 40.0, 55.0):
        sleep_until(t0 + offset)
        hb_sequence += 1
        heartbeat_status, heartbeat_payload = post_playback_event(
            origin, viewer_token, hb["session_id"], hb["generation"],
            hb_token, hb_sequence, "heartbeat", 1000,
        )
        if heartbeat_status != 200 or not isinstance(heartbeat_payload, dict):
            raise QualificationError(f"heartbeat at ~{offset:.0f}s failed: HTTP {heartbeat_status}")
        if heartbeat_payload.get("sequence") != hb_sequence:
            raise QualificationError("heartbeat response sequence was unexpected")
        if heartbeat_payload.get("state") != "playing":
            raise QualificationError("heartbeat changed observed transport state")
        heartbeat_offsets.append(time.monotonic() - t0)
        heartbeat_sequences.append(hb_sequence)
        if offset == 40.0:
            sleep_until(t0 + 50.0)
            query = urllib.parse.quote(no_hb["session_id"], safe="")
            active_status, _headers, active_payload = api_request(
                origin, "GET", f"/api/v1/media/playback?session_id={query}",
                token=viewer_token,
            )
            if (
                active_status != 200
                or not isinstance(active_payload, dict)
                or active_payload.get("active") is not True
                or active_payload.get("state") != "playing"
                or "lease_token" in active_payload
            ):
                raise QualificationError(
                    "no-heartbeat lease was not active before the 60-second TTL"
                )

    # The no-heartbeat lease should expire at about 60 seconds. Observe the
    # first 409 rather than assuming a fixed sleep boundary.
    expired_at: float | None = None
    deadline = t0 + 66.0
    while time.monotonic() < deadline:
        elapsed = time.monotonic() - t0
        if elapsed >= 58.0:
            query = urllib.parse.quote(no_hb["session_id"], safe="")
            status, _headers, payload = api_request(
                origin, "GET", f"/api/v1/media/playback?session_id={query}",
                token=viewer_token,
            )
            if status == 409:
                expired_at = elapsed
                break
            if status != 200 or not isinstance(payload, dict) or payload.get("active") is not True:
                raise QualificationError(
                    f"unexpected no-heartbeat lease state before expiry: HTTP {status}"
                )
        time.sleep(0.25)
    if expired_at is None:
        raise QualificationError("no-heartbeat lease did not expire near the 60-second TTL")
    expired_event_status, _ = post_playback_event(
        origin, viewer_token, no_hb["session_id"], no_hb["generation"],
        no_hb_token, no_hb_sequence + 1, "heartbeat", 1000,
    )
    if expired_event_status != 409:
        raise QualificationError(
            f"expired lease accepted an event: HTTP {expired_event_status}"
        )

    # The renewed lease remains writable past the original 60-second expiry.
    sleep_until(t0 + 61.5)
    query = urllib.parse.quote(hb["session_id"], safe="")
    status, _headers, hb_payload = api_request(
        origin, "GET", f"/api/v1/media/playback?session_id={query}",
        token=viewer_token,
    )
    if (
        status != 200
        or not isinstance(hb_payload, dict)
        or hb_payload.get("active") is not True
        or hb_payload.get("state") != "playing"
        or "lease_token" in hb_payload
    ):
        raise QualificationError(f"renewed heartbeat lease was not active past TTL: HTTP {status}")
    heartbeat_active_at = time.monotonic() - t0
    hb_sequence += 1
    write_status, _ = post_playback_event(
        origin, viewer_token, hb["session_id"], hb["generation"],
        hb_token, hb_sequence, "playing", 2100,
    )
    if write_status != 200:
        raise QualificationError(
            f"renewed lease rejected a write past original TTL: HTTP {write_status}"
        )
    hb_sequence += 1
    close_status, close_payload = post_playback_event(
        origin, viewer_token, hb["session_id"], hb["generation"],
        hb_token, hb_sequence, "closed", 2100,
    )
    if close_status != 200 or not isinstance(close_payload, dict) or close_payload.get("state") != "closed":
        raise QualificationError(f"closing renewed lease failed: HTTP {close_status}")
    assert_lease_expiry_evidence(
        no_heartbeat_active_before_ttl=True,
        no_heartbeat_expired_at_seconds=expired_at,
        heartbeat_offsets=heartbeat_offsets,
        heartbeat_active_at_seconds=heartbeat_active_at,
        heartbeat_sequences=heartbeat_sequences,
    )
    return {
        "no_heartbeat_expired_at_seconds": round(expired_at, 2),
        "heartbeat_offsets": [round(value, 2) for value in heartbeat_offsets],
        "heartbeat_active_at_seconds": round(heartbeat_active_at, 2),
        "heartbeat_sequences": heartbeat_sequences,
        "heartbeat_release_status": close_status,
        "expired_event_status": expired_event_status,
    }


def qualify_revoked_handoff(
    *,
    origin: str,
    viewer_token: str,
    index_path: Path,
    principal_scope: str,
    offer_id: str,
    work_id: str,
    edition_id: str,
    sessions: Sequence[Mapping[str, Any]],
    native_bin: Path,
    mpv: str,
    token_file: Path,
    denied_state_dir: Path,
) -> dict[str, Any]:
    from controller.media_index import MediaIndex  # noqa: PLC0415

    index = MediaIndex(index_path)
    authorized = index.authorize_delivery_offer(principal_scope, offer_id)
    if authorized is None:
        raise QualificationError("offer was not authorized before revocation check")
    _offer, grant = authorized
    if not index.revoke_offer_grant(principal_scope, grant.grant_id):
        raise QualificationError("could not revoke the fixture offer grant")

    quoted_offer = urllib.parse.quote(offer_id, safe="")
    open_status, _headers, _payload = api_request(
        origin, "POST", "/api/v1/media/playback/open", token=viewer_token,
        body={
            "offer_id": offer_id,
            "owner_id": "handoff-revoked-attempt",
            "encoder_id": "direct",
            "destination_id": "local",
        },
    )
    ticket_status, _headers, _payload = api_request(
        origin, "POST", f"/api/v1/media/offers/{quoted_offer}/content-ticket",
        token=viewer_token,
    )
    content_status, _headers, _payload = api_request(
        origin, "GET", f"/api/v1/media/offers/{quoted_offer}/content",
        token=viewer_token,
    )
    progress_status, _headers, _payload = api_request(
        origin, "POST", "/api/v1/media/progress", token=viewer_token,
        body={"offer_id": offer_id, "position_ms": 1000, "duration_ms": 45000},
    )
    session_statuses: dict[str, int] = {}
    event_statuses: dict[str, int] = {}
    for item in sessions:
        session_id = str(item["session_id"])
        query = urllib.parse.quote(session_id, safe="")
        status, _headers, _payload = api_request(
            origin, "GET", f"/api/v1/media/playback?session_id={query}",
            token=viewer_token,
        )
        session_statuses[session_id] = status
        lease_token = item.get("lease_token")
        if isinstance(lease_token, str) and lease_token:
            event_status, _ = post_playback_event(
                origin, viewer_token, session_id, int(item["generation"]),
                lease_token, 1, "heartbeat", 0,
            )
            event_statuses[session_id] = event_status
    native_denied = run_native_denied(
        native_bin=native_bin,
        mpv=mpv,
        origin=origin,
        token_file=token_file,
        state_dir=denied_state_dir,
        work_id=work_id,
        edition_id=edition_id,
    )
    if (
        open_status not in {403, 404}
        or ticket_status not in {403, 404}
        or content_status not in {403, 404}
        or progress_status not in {403, 404}
        or any(status not in {403, 404, 409} for status in session_statuses.values())
        or any(status not in {403, 404, 409} for status in event_statuses.values())
    ):
        raise QualificationError(
            "revoked grant did not deny handoff access: "
            f"open={open_status}, ticket={ticket_status}, content={content_status}, "
            f"progress={progress_status}, sessions={session_statuses}, events={event_statuses}"
        )
    return {
        "grant_revoked": True,
        "open_status": open_status,
        "ticket_status": ticket_status,
        "content_status": content_status,
        "progress_status": progress_status,
        "session_statuses": session_statuses,
        "event_statuses": event_statuses,
        "native_denied": native_denied,
    }


# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    return parser.parse_args(argv)


def run_qualification(_args: argparse.Namespace | None = None) -> dict[str, Any]:
    ffmpeg = shutil.which("ffmpeg")
    ffprobe = shutil.which("ffprobe")
    mpv = shutil.which("mpv")
    if not ffmpeg or not ffprobe:
        raise QualificationError("FFmpeg and FFprobe are required for synthetic media")
    if not mpv:
        raise QualificationError("mpv is required for the headless native client")
    if not SERVICE_SCRIPT.is_file():
        raise QualificationError(f"packaged media service script is missing: {SERVICE_SCRIPT}")
    if not NATIVE_BINARY.is_file() or not os.access(NATIVE_BINARY, os.X_OK):
        raise QualificationError(
            f"release native binary is missing or not executable: {NATIVE_BINARY}; run make media-client"
        )
    sync_playwright = ensure_playwright()

    work = Path(tempfile.mkdtemp(prefix="ozma-media-handoff-"))
    os.chmod(work, 0o700)
    service_root = work / "service"
    service_python: str | None = None
    service_configured = False
    service_started = False
    known_secrets: list[str | None] = []
    try:
        service_python = resolve_service_python(work)
        port = _free_loopback_port()
        origin = f"http://127.0.0.1:{port}"
        assert_loopback_origin(origin)
        setup = run_service_command(
            service_python, ["setup", "--port", str(port)], service_root,
        )
        service_configured = True
        env_file = Path(setup["env_file"])
        env = read_private_env(env_file)
        username = env["OZMA_MEDIA_SERVICE_LOGIN_USERNAME"]
        password = env["OZMA_MEDIA_SERVICE_LOGIN_PASSWORD"]
        known_secrets.append(password)
        principal_scope = env["OZMA_MEDIA_PRINCIPAL_SCOPE"]
        index_path = Path(env["OZMA_MEDIA_INDEX_PATH"])
        source, media_duration = generate_synthetic_media(
            service_root / "media", ffmpeg, ffprobe,
        )
        scan = run_service_command(service_python, ["scan"], service_root)
        started = run_service_command(service_python, ["start"], service_root)
        service_started = True
        health = run_service_command(service_python, ["health"], service_root)
        if health.get("origin") != origin or health.get("auth", {}).get("ok") is not True:
            raise QualificationError("disposable service did not report authenticated loopback health")
        print(
            f"Disposable packaged service ready on loopback ({origin}); "
            f"synthetic H.264/AAC clip {source.name} {media_duration:.2f}s, "
            f"scanned={scan.get('scanned')}, offers={scan.get('offers_published')}."
        )

        # Use the existing desktop login helper to create a private token file
        # without putting credential values in argv or output.
        sys.path.insert(0, str(DESKTOP_ROOT))
        from ozma_media_desktop.login import login_and_store  # noqa: PLC0415
        token_file = work / "viewer.token"
        login_meta = login_and_store(origin, username, password, token_file)
        if login_meta.get("mode") != "0600" or not token_file.is_file():
            raise QualificationError("existing auth helper did not create a private token file")
        viewer_token = token_file.read_text(encoding="utf-8").strip()
        if not viewer_token:
            raise QualificationError("auth helper token file was empty")
        known_secrets.append(viewer_token)

        status, _headers, browse = api_request(
            origin, "GET", "/api/v1/media/catalog/browse?limit=10", token=viewer_token,
        )
        if status != 200 or not isinstance(browse, dict) or not isinstance(browse.get("items"), list):
            raise QualificationError(f"authenticated catalog browse failed: HTTP {status}")
        item = next(
            (candidate for candidate in browse["items"] if candidate.get("title") == FIXTURE_TITLE),
            None,
        )
        if item is None or not isinstance(item.get("media_identity"), dict):
            raise QualificationError("scanned synthetic fixture was not visible in the catalog")
        work_id = item["media_identity"]["work_id"]
        edition_id = item["media_identity"]["edition_id"]
        query = urllib.parse.urlencode({"work_id": work_id, "edition_id": edition_id})
        status, _headers, selection = api_request(
            origin, "GET", f"/api/v1/media/offers/select?{query}", token=viewer_token,
        )
        if status != 200 or not isinstance(selection, dict) or not isinstance(selection.get("offer"), dict):
            raise QualificationError(f"exact-edition offer selection failed: HTTP {status}")
        offer = selection["offer"]
        if (
            offer.get("work_id") != work_id
            or offer.get("edition_id") != edition_id
            or not offer.get("offer_id")
        ):
            raise QualificationError("selected offer did not match the exact fixture edition")

        with sync_playwright() as playwright:
            browser_result = qualify_browser_forward(
                playwright, origin, username, password, viewer_token, offer,
                secret_sink=known_secrets,
            )
            old_lease_token = browser_result["lease_token"]
            known_secrets.append(old_lease_token)
            stored_browser_progress = browser_result["stored_after_stop"]
            saved_browser_position_ms = int(stored_browser_progress["position_ms"])
            print(
                "Browser forward handoff qualified: started "
                f"{browser_result['start_seconds']:.2f}s, advanced to "
                f"{browser_result['advanced_seconds']:.2f}s, paused "
                f"{int(browser_result['paused_position_ms']) / 1000:.2f}s, seeked "
                f"{int(browser_result['seek_position_ms']) / 1000:.2f}s, resumed, "
                f"saved progress {saved_browser_position_ms}ms, explicitly closed "
                f"lease {browser_result['session_id']} (HTTP {browser_result['stale_credential_status']} "
                "for its later stale credential); same-owner conflict HTTP "
                f"{browser_result['conflict_status']}, invalid active token HTTP "
                f"{browser_result['invalid_active_token_status']}."
            )

            native_result = qualify_native_handoff(
                native_bin=NATIVE_BINARY,
                mpv=mpv,
                origin=origin,
                token_file=token_file,
                viewer_token=viewer_token,
                state_dir=work / "native-state",
                work_id=work_id,
                edition_id=edition_id,
                offer_id=offer["offer_id"],
                browser_result=browser_result,
                saved_position_ms=saved_browser_position_ms,
            )
            stored_after_native = get_playback_progress(origin, viewer_token, offer)
            if stored_after_native is None:
                raise QualificationError("native stop did not persist viewer progress")
            saved_native_position_ms = int(stored_after_native["position_ms"])
            if abs(saved_native_position_ms - native_result["final_position_ms"]) > 1500:
                raise QualificationError(
                    "native persisted progress did not match its stopped position: "
                    f"stored={saved_native_position_ms}ms stopped={native_result['final_position_ms']}ms"
                )
            if saved_native_position_ms <= saved_browser_position_ms + 200:
                raise QualificationError("native playback did not advance and persist beyond browser progress")
            print(
                "Native handoff qualified: exact edition selected, resumed controller progress "
                f"{native_result['resume_position_ms']}ms, advanced "
                f"{native_result['initial_position_ms']}ms -> {native_result['advanced_position_ms']}ms, "
                f"closed lease {native_result['session_id']}, persisted {saved_native_position_ms}ms; "
                f"previous browser lease credential rejected on native lease "
                f"(HTTP {native_result['old_token_on_new_status']})."
            )

            reverse_result = qualify_browser_reverse(
                playwright,
                origin,
                username,
                password,
                viewer_token,
                offer,
                saved_position_ms=saved_native_position_ms,
                secret_sink=known_secrets,
            )
            print(
                "Reverse browser handoff qualified: Continue Watching resumed near "
                f"{saved_native_position_ms / 1000:.2f}s at "
                f"{reverse_result['start_seconds']:.2f}s and advanced to "
                f"{reverse_result['advanced_seconds']:.2f}s, then explicitly closed "
                f"lease {reverse_result['session_id']}."
            )
            reverse_lease_token = str(reverse_result.get("lease_token") or "")
            if not reverse_lease_token:
                raise QualificationError("reverse browser lease token was not captured")
            known_secrets.append(reverse_lease_token)

        expiry_result = qualify_lease_expiry(origin, viewer_token, offer["offer_id"])
        print(
            "Lease expiry qualified: no-heartbeat lease expired at "
            f"{expiry_result['no_heartbeat_expired_at_seconds']:.2f}s (HTTP "
            f"{expiry_result['expired_event_status']} for its late event); renewed lease "
            f"with heartbeats at {expiry_result['heartbeat_offsets']}s remained active at "
            f"{expiry_result['heartbeat_active_at_seconds']:.2f}s and accepted a write "
            "past the original TTL."
        )

        revoked_result = qualify_revoked_handoff(
            origin=origin,
            viewer_token=viewer_token,
            index_path=index_path,
            principal_scope=principal_scope,
            offer_id=offer["offer_id"],
            work_id=work_id,
            edition_id=edition_id,
            sessions=(
                {
                    "session_id": browser_result["session_id"],
                    "generation": browser_result["generation"],
                    "lease_token": browser_result.get("lease_token"),
                },
                {
                    "session_id": native_result["session_id"],
                    "generation": native_result["generation"],
                },
                {
                    "session_id": reverse_result["session_id"],
                    "generation": reverse_result["generation"],
                    "lease_token": reverse_result.get("lease_token"),
                },
            ),
            native_bin=NATIVE_BINARY,
            mpv=mpv,
            token_file=token_file,
            denied_state_dir=work / "native-denied-state",
        )
        print(
            "Revoked-grant denial qualified: open="
            f"HTTP {revoked_result['open_status']}, content-ticket="
            f"HTTP {revoked_result['ticket_status']}, content="
            f"HTTP {revoked_result['content_status']}, progress="
            f"HTTP {revoked_result['progress_status']}, native CLI denied without playback."
        )
        print(
            "Scope: one local loopback controller process; writer exclusivity is per viewer+owner "
            "in that process. No distributed fencing, external hardware, or live provider was claimed "
            "or contacted."
        )
        print("PASS: local cross-client browser/native media handoff qualification completed.")
        browser_result["lease_token"] = ""
        reverse_result["lease_token"] = ""
        old_lease_token = ""
        return {
            "ok": True,
            "browser": {
                "start_seconds": browser_result["start_seconds"],
                "advanced_seconds": browser_result["advanced_seconds"],
                "paused_position_ms": browser_result["paused_position_ms"],
                "seek_position_ms": browser_result["seek_position_ms"],
                "saved_position_ms": saved_browser_position_ms,
                "session_id": browser_result["session_id"],
                "stale_credential_status": browser_result["stale_credential_status"],
                "conflict_status": browser_result["conflict_status"],
                "invalid_active_token_status": browser_result["invalid_active_token_status"],
            },
            "native": {
                "session_id": native_result["session_id"],
                "resume_position_ms": native_result["resume_position_ms"],
                "advanced_position_ms": native_result["advanced_position_ms"],
                "saved_position_ms": saved_native_position_ms,
                "old_token_on_new_status": native_result["old_token_on_new_status"],
            },
            "reverse_browser": {
                "session_id": reverse_result["session_id"],
                "start_seconds": reverse_result["start_seconds"],
                "advanced_seconds": reverse_result["advanced_seconds"],
            },
            "lease_expiry": expiry_result,
            "revoked_handoff": revoked_result,
        }
    except QualificationError as exc:
        raise QualificationError(redact_secrets(str(exc), known_secrets)) from None
    except Exception as exc:  # noqa: BLE001 - keep errors free of secrets
        raise QualificationError(
            redact_secrets(f"{type(exc).__name__}: {exc}", known_secrets)
        ) from None
    finally:
        _clear_string_references(known_secrets)
        if service_started and service_python is not None:
            try:
                run_service_command(service_python, ["stop"], service_root, timeout=30.0)
            except Exception:  # noqa: BLE001 - teardown is best effort and never prints secrets
                pass
        elif service_configured and service_python is not None:
            try:
                run_service_command(service_python, ["stop"], service_root, timeout=30.0)
            except Exception:  # noqa: BLE001
                pass
        shutil.rmtree(work, ignore_errors=True)


def _clear_string_references(secrets: list[str | None]) -> None:
    for index in range(len(secrets)):
        secrets[index] = None
    secrets.clear()


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        run_qualification(args)
        return 0
    except Exception as exc:  # noqa: BLE001 - report redacted error without secrets
        message = redact_secrets(f"{type(exc).__name__}: {exc}", [])
        print(f"ERROR: {message}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
