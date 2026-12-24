#!/usr/bin/env python3
"""Rehearse Python-only local media rollback against the packaged service.

Scope and non-claims
--------------------
This script exercises the packaged, loopback-only Python media service
(``scripts/ozma_media_service.py``) with a generated synthetic clip in a
private temporary directory.  It saves authenticated playback progress, opens
an exclusive process-local playback owner lease, stops the service, creates a
private SQLite snapshot, injects a controlled candidate failure, restores the
prior snapshot through the real ``scripts/media_migration_restore.py`` path,
and starts a single Python owner again.

It qualifies only same-host Python local recovery and stop-then-start
single-Python-owner hand-off.  It is not Rust cutover sign-off: it does not
exercise Rust media code, Rust ownership/fencing epochs, provider-backed
cutover, Jellyfin client rollback, clean-host or physical host recovery, or
external credentials.  It never contacts a provider, never uses a live or
production Ozma path, and never prints credentials or lease secrets.
"""

from __future__ import annotations

import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import site
import socket
import sqlite3
import stat
import subprocess
import sys
import tempfile
from typing import Any, Callable
from urllib.parse import quote

import httpx

REPO_ROOT = Path(__file__).resolve().parents[1]
CONTROLLER_DIR = REPO_ROOT / "controller"
for _search_path in (str(CONTROLLER_DIR), str(REPO_ROOT)):
    if _search_path not in sys.path:
        sys.path.insert(0, _search_path)

from controller.media_index import MediaIndex  # noqa: E402
from controller.users import UserManager  # noqa: E402

SERVICE_SCRIPT = REPO_ROOT / "scripts" / "ozma_media_service.py"
RESTORE_SCRIPT = REPO_ROOT / "scripts" / "media_migration_restore.py"

REPORT_SCHEMA = "ozma.media-rollback-rehearsal/1"
SCOPE_LABEL = "python-local-recovery-only"

CLIP_NAME = "Rollback Clip.mp4"
CLIP_DURATION_SECONDS = 3
PROGRESS_DURATION_MS = 3000
BASELINE_POSITION_MS = 1200
CANDIDATE_POSITION_MS = 2400
OTHER_VIEWER_USERNAME = "rollback-other"
PLAYBACK_OWNER_ID = "rollback-owner"
PLAYBACK_ENCODER_ID = "libx264"
PLAYBACK_DESTINATION_ID = "local"

# Well-known live/production locations are rejected lexically and after
# resolution, even if a caller passes a symlink to one through --tmp-parent.
FORBIDDEN_LIVE_ROOTS = (
    Path("/etc/ozma"),
    Path("/etc/ozma-media"),
    Path("/var/lib/ozma"),
    Path("/var/lib/ozma-node"),
    Path("/var/lib/ozma-media"),
    Path("/run/ozma"),
    Path("/run/ozma-node"),
)

FaultHook = Callable[[str, dict[str, Any]], None]


class RollbackRehearsalError(RuntimeError):
    """A sanitized rehearsal failure without credentials or lease secrets."""


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise RollbackRehearsalError(message)


def _forbidden_roots() -> tuple[Path, ...]:
    roots = list(FORBIDDEN_LIVE_ROOTS) + [
        Path.home() / ".config" / "ozma",
        REPO_ROOT / "controller",
    ]
    checked: list[Path] = []
    for root in roots:
        checked.append(Path(os.path.normpath(str(root))))
        try:
            checked.append(root.resolve(strict=False))
        except OSError:
            pass
    return tuple(dict.fromkeys(checked))


def _is_under(path: Path, root: Path) -> bool:
    try:
        return path == root or path.is_relative_to(root)
    except ValueError:
        return False


def validate_isolated_directory(path: str | Path, label: str = "directory") -> Path:
    """Require a real, private directory outside live/production Ozma paths."""
    text = str(path)
    if not text or text != text.strip() or any(ord(char) < 32 or ord(char) == 127 for char in text):
        raise RollbackRehearsalError(f"{label} contains unsafe characters.")
    candidate = Path(os.path.normpath(os.path.expanduser(text)))
    if not candidate.is_absolute():
        raise RollbackRehearsalError(f"{label} must be an absolute path.")
    resolved = candidate.resolve(strict=False)
    for forbidden in _forbidden_roots():
        if _is_under(candidate, forbidden) or _is_under(resolved, forbidden):
            raise RollbackRehearsalError(f"{label} must not use a live or production Ozma path.")
    try:
        info = candidate.lstat()
    except OSError as exc:
        raise RollbackRehearsalError(f"{label} is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        raise RollbackRehearsalError(f"{label} must be a real, non-symlink directory.")
    if stat.S_IMODE(info.st_mode) & 0o077:
        raise RollbackRehearsalError(f"{label} must be private (mode 0700).")
    return candidate


def _require_private_file(path: Path, label: str) -> os.stat_result:
    try:
        info = path.lstat()
    except OSError as exc:
        raise RollbackRehearsalError(f"{label} is unavailable.") from exc
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise RollbackRehearsalError(f"{label} must be a regular, non-symlink file.")
    if stat.S_IMODE(info.st_mode) & 0o077:
        raise RollbackRehearsalError(f"{label} must be private (mode 0600).")
    return info


def _isolated_env() -> dict[str, str]:
    """Build a child environment without ambient OZMA or proxy settings."""
    env = {
        key: value for key, value in os.environ.items()
        if not key.startswith("OZMA_")
        and key.lower() not in {"http_proxy", "https_proxy", "all_proxy"}
    }
    env["NO_PROXY"] = "127.0.0.1,localhost,::1"
    return env


def _free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        port = int(sock.getsockname()[1])
    if port == 7380:
        raise RollbackRehearsalError("Ephemeral loopback port collided with the reserved controller port.")
    return port


def _service_detail(payload: dict[str, Any]) -> str:
    error = payload.get("error")
    if isinstance(error, str) and error.strip():
        return error[:200]
    checks = payload.get("checks")
    if isinstance(checks, list):
        failed = [
            str(item.get("name")) for item in checks
            if isinstance(item, dict) and not item.get("ok")
        ]
        if failed:
            return "failed checks: " + ", ".join(failed[:8])
    return "operation was not ok"


def _probe_service_python(python: str, empty_home: Path) -> bool:
    try:
        completed = subprocess.run(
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
    return completed.returncode == 0


def _resolve_service_python(temp_root: Path) -> str:
    """Find an interpreter whose packages survive the service's isolated HOME."""
    probe_home = temp_root / "probe-home"
    probe_home.mkdir(mode=0o700, exist_ok=True)
    os.chmod(probe_home, 0o700)
    explicit = os.environ.get("OZMA_ROLLBACK_SERVICE_PYTHON")
    candidates: list[str] = []
    if explicit:
        candidates.append(explicit)
    candidates.extend(filter(None, (
        sys.executable, shutil.which("python3"), shutil.which("python"),
    )))
    seen: set[str] = set()
    for candidate in candidates:
        resolved = str(Path(candidate).resolve())
        if resolved in seen:
            continue
        seen.add(resolved)
        if _probe_service_python(candidate, probe_home):
            return candidate
    venv_dir = temp_root / "service-venv"
    try:
        subprocess.run(
            [sys.executable, "-m", "venv", "--system-site-packages", str(venv_dir)],
            check=True, capture_output=True, text=True, timeout=60,
        )
    except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
        raise RollbackRehearsalError(
            "No Python interpreter with httpx/fastapi/uvicorn is available for the packaged service."
        ) from exc
    venv_python = str(venv_dir / "bin" / "python")
    user_site = site.getusersitepackages()
    if user_site and Path(user_site).is_dir():
        try:
            site_dir = subprocess.run(
                [venv_python, "-c", "import site; print(site.getsitepackages()[0])"],
                check=True, capture_output=True, text=True, timeout=30,
            ).stdout.strip()
            if site_dir:
                Path(site_dir, "user-site.pth").write_text(user_site + "\n", encoding="utf-8")
        except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
            pass
    if not _probe_service_python(venv_python, probe_home):
        raise RollbackRehearsalError(
            "No Python interpreter with httpx/fastapi/uvicorn is available for the packaged service."
        )
    return venv_python


def _run_service(
    args: list[str],
    *,
    root: Path,
    env_file: Path | None = None,
    timeout: float = 90.0,
    require_ok: bool = True,
    python: str = sys.executable,
) -> tuple[int, dict[str, Any]]:
    command = [python, str(SERVICE_SCRIPT), *args, "--root", str(root)]
    if env_file is not None:
        command.extend(["--env-file", str(env_file)])
    try:
        completed = subprocess.run(
            command,
            cwd=REPO_ROOT,
            env=_isolated_env(),
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        raise RollbackRehearsalError(f"service {args[0]} timed out.") from exc
    raw = (completed.stdout or completed.stderr or "").strip()
    try:
        payload = json.loads(raw) if raw else {}
    except json.JSONDecodeError as exc:
        raise RollbackRehearsalError(f"service {args[0]} returned non-JSON output.") from exc
    if not isinstance(payload, dict):
        raise RollbackRehearsalError(f"service {args[0]} returned an unexpected JSON shape.")
    if require_ok and (completed.returncode != 0 or not payload.get("ok")):
        raise RollbackRehearsalError(
            f"service {args[0]} failed: {_service_detail(payload)}"
        )
    return completed.returncode, payload


def _generate_clip(path: Path) -> tuple[str, int]:
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg or not shutil.which("ffprobe"):
        raise RollbackRehearsalError("ffmpeg and ffprobe are required for the rollback rehearsal.")
    try:
        completed = subprocess.run(
            [
                ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
                "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
                "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
                "-t", str(CLIP_DURATION_SECONDS),
                "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                "-c:a", "aac", "-b:a", "64k",
                "-movflags", "+faststart", str(path),
            ],
            cwd=REPO_ROOT,
            env=_isolated_env(),
            capture_output=True,
            text=True,
            timeout=60,
        )
    except subprocess.TimeoutExpired as exc:
        raise RollbackRehearsalError("Synthetic clip generation timed out.") from exc
    if completed.returncode != 0 or not path.is_file():
        raise RollbackRehearsalError("Synthetic clip generation failed.")
    os.chmod(path, 0o600)
    data = path.read_bytes()
    _require(len(data) > 1024, "Generated clip is unexpectedly small.")
    return hashlib.sha256(data).hexdigest(), len(data)


def _read_private_env(path: Path) -> dict[str, str]:
    _require_private_file(path, "Service environment file")
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise RollbackRehearsalError("Service environment file could not be read.") from exc
    values: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("export "):
            line = line[7:].strip()
        _require("=" in line, "Service environment line is malformed.")
        key, value = line.split("=", 1)
        _require(bool(re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key)), "Service environment key is invalid.")
        _require(key not in values, "Service environment repeats a key.")
        values[key] = value
    return values


def _write_private_new_file(path: Path, payload: bytes) -> None:
    if path.exists() or path.is_symlink():
        raise RollbackRehearsalError("Private destination already exists.")
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags, 0o600)
    except OSError as exc:
        raise RollbackRehearsalError("Private destination could not be created.") from exc
    os.fchmod(fd, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(payload)
        stream.flush()
        os.fsync(stream.fileno())


def _write_private_env_rewrite(
    env_path: Path,
    *,
    replace_key: str,
    replacement: str | None,
    new_path: Path | None = None,
) -> None:
    """Atomically write a 0600 env file, optionally rewriting one key."""
    _require_private_file(env_path, "Service environment file")
    lines = env_path.read_text(encoding="utf-8").splitlines()
    rewritten: list[str] = []
    replaced = 0
    for raw in lines:
        stripped = raw.strip()
        if stripped and not stripped.startswith("#") and "=" in stripped:
            key = stripped.split("=", 1)[0]
            if key == replace_key and replacement is not None:
                rewritten.append(f"{key}={replacement}")
                replaced += 1
                continue
        rewritten.append(raw)
    if new_path is not None:
        _require(replaced == 1, "Expected one service index setting to rewrite.")
    text = "\n".join(rewritten) + "\n"
    parent = env_path.parent
    _require(parent.is_dir() and not parent.is_symlink(), "Service environment parent is unsafe.")
    temp_fd, temp_name = tempfile.mkstemp(prefix=".media.env-", dir=parent)
    temporary = Path(temp_name)
    try:
        os.fchmod(temp_fd, 0o600)
        with os.fdopen(temp_fd, "w", encoding="utf-8") as stream:
            stream.write(text)
            stream.flush()
            os.fsync(stream.fileno())
        if new_path is not None:
            os.replace(temporary, new_path)
        else:
            os.replace(temporary, env_path)
        os.chmod(new_path if new_path is not None else env_path, 0o600)
    finally:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def _run_restore(restore_script: Path, source: Path, destination: Path) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            [sys.executable, str(restore_script), str(source), str(destination)],
            cwd=REPO_ROOT,
            env=_isolated_env(),
            capture_output=True,
            text=True,
            timeout=60,
        )
    except subprocess.TimeoutExpired as exc:
        raise RollbackRehearsalError("Snapshot restore timed out.") from exc


def _sqlite_snapshot_state(
    path: Path, principal_scope: str, offer_id: str, work_id: str, edition_id: str,
) -> dict[str, Any]:
    _require_private_file(path, "SQLite snapshot")
    try:
        with closing(sqlite3.connect(f"{path.as_uri()}?mode=ro", uri=True)) as db:
            integrity = db.execute("PRAGMA integrity_check").fetchone()
            _require(integrity is not None and integrity[0] == "ok", "SQLite snapshot integrity check failed.")
            progress = db.execute(
                "SELECT position_ms,duration_ms,watched,updated_at FROM media_playback_progress "
                "WHERE principal_scope=? AND work_id=? AND edition_id=?",
                (principal_scope, work_id, edition_id),
            ).fetchone()
            grant = db.execute(
                "SELECT COUNT(*) FROM media_offer_grants "
                "WHERE principal_scope=? AND offer_id=? AND revoked_at IS NULL",
                (principal_scope, offer_id),
            ).fetchone()
    except sqlite3.Error as exc:
        raise RollbackRehearsalError("SQLite snapshot could not be inspected.") from exc
    return {
        "integrity": integrity[0],
        "progress": progress,
        "active_grants": int(grant[0]) if grant else 0,
    }


def _pid_alive(pid: int) -> bool:
    try:
        stat_text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    except OSError:
        return False
    end = stat_text.rfind(")")
    if end < 0 or end + 2 >= len(stat_text):
        return False
    if stat_text[end + 2:end + 3] == "Z":
        return False
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def _managed_service_pids(env_file: Path, service_script: Path = SERVICE_SCRIPT) -> list[int]:
    """Find live packaged-service processes bound to one private env file."""
    target = str(env_file)
    script = str(service_script)
    pids: list[int] = []
    try:
        entries = list(Path("/proc").iterdir())
    except OSError:
        return pids
    for entry in entries:
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            raw = (entry / "cmdline").read_bytes()
        except OSError:
            continue
        args = [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]
        if script in args and "run" in args and target in args and _pid_alive(pid):
            pids.append(pid)
    return sorted(pids)


def _stop_managed_service(
    root: Path, env_file: Path | None, *, python: str = sys.executable,
) -> dict[str, Any]:
    result: dict[str, Any] = {"stop_ok": True, "forced": False, "remaining_pids": []}
    if not root.exists():
        return result
    env_path = env_file if env_file is not None and env_file.exists() else root / "media.env"
    if env_path.exists():
        try:
            _run_service(
                ["stop", "--timeout", "5"], root=root, env_file=env_path,
                timeout=20, require_ok=False, python=python,
            )
        except RollbackRehearsalError:
            result["stop_ok"] = False
    target_env = env_path if env_path.exists() else (env_file or root / "media.env")
    remaining = _managed_service_pids(target_env)
    if remaining:
        result["forced"] = True
        for pid in remaining:
            try:
                os.kill(pid, 15)
            except OSError:
                pass
        deadline = 3.0
        while deadline > 0 and any(_pid_alive(pid) for pid in remaining):
            import time
            time.sleep(0.1)
            deadline -= 0.1
        for pid in remaining:
            if _pid_alive(pid):
                try:
                    os.kill(pid, 9)
                except OSError:
                    pass
    # Remove only this rehearsal root's PID file if the service left it behind.
    pid_path = root / "run" / "controller.pid"
    if pid_path.exists():
        try:
            data = json.loads(pid_path.read_text(encoding="utf-8"))
            pid = data.get("pid") if isinstance(data, dict) else None
            marker = data.get("marker") if isinstance(data, dict) else None
            if isinstance(pid, int) and pid > 1 and isinstance(marker, str):
                try:
                    environ = Path(f"/proc/{pid}/environ").read_bytes()
                    expected = f"OZMA_MEDIA_SERVICE_PID_MARKER={marker}".encode()
                    if expected in environ.split(b"\0") and _pid_alive(pid):
                        os.kill(pid, 9)
                except OSError:
                    pass
            if not isinstance(pid, int) or not _pid_alive(pid):
                pid_path.unlink()
        except (OSError, ValueError, json.JSONDecodeError):
            pass
    result["remaining_pids"] = sorted(
        set(_managed_service_pids(target_env)) | set(_managed_service_pids(root / "media.env"))
    )
    return result


def _client(origin: str) -> httpx.Client:
    return httpx.Client(
        base_url=origin,
        timeout=15.0,
        trust_env=False,
        follow_redirects=False,
    )


def _request(
    client: httpx.Client,
    method: str,
    path: str,
    *,
    token: str | None = None,
    params: dict[str, str] | None = None,
    json_body: dict[str, Any] | None = None,
    headers: dict[str, str] | None = None,
) -> httpx.Response:
    merged = dict(headers or {})
    if token is not None:
        merged["Authorization"] = f"Bearer {token}"
    return client.request(method, path, params=params, json=json_body, headers=merged)


def _json_body(response: httpx.Response) -> dict[str, Any]:
    try:
        body = response.json()
    except ValueError:
        return {}
    return body if isinstance(body, dict) else {}


def _login(client: httpx.Client, username: str, password: str) -> tuple[str, str]:
    response = _request(
        client, "POST", "/api/v1/auth/token",
        json_body={"username": username, "password": password},
    )
    _require(response.status_code == 200, "Named viewer login failed.")
    body = _json_body(response)
    token = body.get("token")
    user = body.get("user")
    user_id = user.get("id") if isinstance(user, dict) else None
    _require(isinstance(token, str) and bool(token), "Named viewer login returned no token.")
    _require(isinstance(user_id, str) and bool(user_id), "Named viewer login returned no user identity.")
    return token, user_id


def _add_other_viewer(root: Path) -> tuple[str, str]:
    users_path = root / "state" / "users.json"
    _require_private_file(users_path, "Service users database")
    password = secrets.token_urlsafe(24)
    manager = UserManager(users_path)
    manager.create_user(OTHER_VIEWER_USERNAME, "Rollback Other Viewer", password, role="member")
    _require_private_file(users_path, "Service users database")
    return OTHER_VIEWER_USERNAME, password


def _invoke_hook(fault_hook: FaultHook | None, stage: str, state: dict[str, Any]) -> None:
    if fault_hook is not None:
        fault_hook(stage, dict(state))


def _select_offer(
    client: httpx.Client, token: str | None, work_id: str, edition_id: str,
) -> httpx.Response:
    return _request(
        client, "GET", "/api/v1/media/offers/select", token=token,
        params={"work_id": work_id, "edition_id": edition_id},
    )


def _content_url(offer_id: str) -> str:
    return f"/api/v1/media/offers/{quote(offer_id, safe='')}/content"


def _progress_url() -> str:
    return "/api/v1/media/progress"


def _save_progress(
    client: httpx.Client, token: str | None, offer_id: str, position_ms: int, duration_ms: int,
) -> httpx.Response:
    return _request(
        client, "POST", _progress_url(), token=token,
        json_body={
            "offer_id": offer_id,
            "position_ms": position_ms,
            "duration_ms": duration_ms,
        },
    )


def _get_progress(
    client: httpx.Client, token: str | None, work_id: str, edition_id: str,
) -> httpx.Response:
    return _request(
        client, "GET", _progress_url(), token=token,
        params={"work_id": work_id, "edition_id": edition_id},
    )


def run_rehearsal(
    *,
    tmp_parent: str | Path | None = None,
    fault_hook: FaultHook | None = None,
) -> dict[str, Any]:
    """Run one isolated Python-only media rollback rehearsal and return a safe report."""
    parent = Path(tmp_parent) if tmp_parent is not None else None
    if parent is not None:
        _require(parent.exists() and parent.is_dir(), "Temporary parent directory is unavailable.")
        resolved_parent = parent.resolve(strict=True)
        for forbidden in _forbidden_roots():
            if _is_under(Path(os.path.normpath(str(parent))), forbidden) or _is_under(resolved_parent, forbidden):
                raise RollbackRehearsalError("Temporary parent must not use a live or production Ozma path.")
    temp_root = Path(tempfile.mkdtemp(
        prefix="ozma-media-rollback-",
        dir=str(resolved_parent) if parent is not None else None,
    ))
    os.chmod(temp_root, 0o700)
    service_root = temp_root / "service"
    state: dict[str, Any] = {
        "temp_root": temp_root,
        "service_root": service_root,
        "env_file": service_root / "media.env",
        "service_running": False,
    }
    cleanup: dict[str, Any] = {}
    report: dict[str, Any] | None = None
    try:
        validate_isolated_directory(temp_root, "Temporary rehearsal root")
        _require(
            SERVICE_SCRIPT.is_file() and RESTORE_SCRIPT.is_file(),
            "Packaged media service or restore script is missing.",
        )
        service_python = _resolve_service_python(temp_root)
        state["service_python"] = service_python
        port = _free_loopback_port()
        _run_service(
            ["setup", "--port", str(port)], root=service_root, python=service_python,
        )
        env_path = service_root / "media.env"
        state["env_file"] = env_path
        _require_private_file(env_path, "Service environment file")
        _require(
            env_path.resolve().is_relative_to(temp_root.resolve())
            and service_root.resolve().is_relative_to(temp_root.resolve()),
            "Service paths escaped the private temporary root.",
        )
        clip_path = service_root / "media" / CLIP_NAME
        clip_sha256, clip_size = _generate_clip(clip_path)
        _invoke_hook(fault_hook, "after_setup", state)

        _, scan = _run_service(["scan"], root=service_root, python=service_python)
        _require(int(scan.get("scanned", 0)) >= 1, "Packaged scan did not register the generated clip.")
        _require(int(scan.get("offers_published", 0)) >= 1, "Packaged scan did not publish a media offer.")
        other_username, other_password = _add_other_viewer(service_root)

        _, start = _run_service(["start"], root=service_root, python=service_python)
        _require(bool(start.get("running")), "Packaged Python service did not start.")
        old_pid = int(start.get("pid", 0))
        _require(old_pid > 1, "Packaged service did not report a managed PID.")
        state["service_running"] = True
        _require(
            _managed_service_pids(env_path) == [old_pid],
            "Expected exactly one Python media owner process after start.",
        )
        _, health = _run_service(["health"], root=service_root, python=service_python)
        _require(bool(health.get("ok")), "Packaged service health check failed.")
        env = _read_private_env(env_path)
        _require(env.get("OZMA_API_HOST") == "127.0.0.1", "Service did not bind loopback.")
        _require(not any(key.startswith("OZMA_JELLYFIN_") for key in env), "Unexpected provider configuration in isolated service.")
        origin = f"http://127.0.0.1:{port}"
        _require(str(start.get("origin")) == origin, "Service origin did not match the loopback listener.")
        owner_username = env.get("OZMA_MEDIA_SERVICE_LOGIN_USERNAME", "")
        owner_password = env.get("OZMA_MEDIA_SERVICE_LOGIN_PASSWORD", "")
        principal_scope = env.get("OZMA_MEDIA_PRINCIPAL_SCOPE", "")
        principal_user_id = env.get("OZMA_MEDIA_PRINCIPAL_USER_ID", "")
        live_index = Path(env.get("OZMA_MEDIA_INDEX_PATH", ""))
        _require(live_index.is_absolute() and live_index.is_relative_to(temp_root), "Live index escaped the private temporary root.")
        _invoke_hook(fault_hook, "after_start", state)

        with _client(origin) as client:
            owner_token, owner_user_id = _login(client, owner_username, owner_password)
            _require(owner_user_id == principal_user_id, "Owner login did not match the bound principal.")
            other_token, other_user_id = _login(client, other_username, other_password)
            _require(other_user_id != owner_user_id, "Second viewer unexpectedly shared the owner identity.")

            browse = _request(
                client, "GET", "/api/v1/media/catalog/browse", token=owner_token,
                params={"limit": "100"},
            )
            _require(browse.status_code == 200, "Authenticated catalog browse failed.")
            items = _json_body(browse).get("items")
            _require(isinstance(items, list) and len(items) == 1, "Expected one catalog item from the generated clip.")
            identity = items[0].get("media_identity") if isinstance(items[0], dict) else None
            _require(isinstance(identity, dict), "Catalog item has no media identity.")
            work_id = identity.get("work_id")
            edition_id = identity.get("edition_id")
            _require(isinstance(work_id, str) and bool(work_id), "Catalog work identity is missing.")
            _require(isinstance(edition_id, str) and bool(edition_id), "Catalog edition identity is missing.")

            owner_select = _select_offer(client, owner_token, work_id, edition_id)
            _require(owner_select.status_code == 200, "Owner offer selection failed.")
            select_body = _json_body(owner_select)
            offer = select_body.get("offer")
            _require(isinstance(offer, dict), "Offer selection returned no offer.")
            offer_id = offer.get("offer_id")
            _require(isinstance(offer_id, str) and bool(offer_id), "Offer identity is missing.")
            _require(offer.get("work_id") == work_id and offer.get("edition_id") == edition_id, "Selected offer identity drifted.")
            _require(_select_offer(client, None, work_id, edition_id).status_code == 401, "Unauthenticated offer selection was not denied.")
            _require(_select_offer(client, other_token, work_id, edition_id).status_code == 403, "Second viewer offer selection was not denied.")

            _require(_save_progress(client, None, offer_id, BASELINE_POSITION_MS, PROGRESS_DURATION_MS).status_code == 401, "Unauthenticated progress write was not denied.")
            _require(_save_progress(client, other_token, offer_id, BASELINE_POSITION_MS, PROGRESS_DURATION_MS).status_code == 403, "Second viewer progress write was not denied.")
            _require(_get_progress(client, other_token, work_id, edition_id).status_code == 403, "Second viewer progress read was not denied.")
            _require(_get_progress(client, None, work_id, edition_id).status_code == 401, "Unauthenticated progress read was not denied.")
            saved = _save_progress(client, owner_token, offer_id, BASELINE_POSITION_MS, PROGRESS_DURATION_MS)
            _require(saved.status_code == 200, "Authenticated progress save failed.")
            saved_progress = _json_body(saved).get("progress")
            _require(
                isinstance(saved_progress, dict)
                and saved_progress.get("position_ms") == BASELINE_POSITION_MS
                and saved_progress.get("duration_ms") == PROGRESS_DURATION_MS
                and saved_progress.get("watched") is False,
                "Saved progress did not match the requested baseline.",
            )
            observed = _get_progress(client, owner_token, work_id, edition_id)
            _require(observed.status_code == 200, "Authenticated progress read failed.")
            observed_progress = _json_body(observed).get("progress")
            _require(
                isinstance(observed_progress, dict)
                and observed_progress.get("position_ms") == BASELINE_POSITION_MS,
                "Baseline progress was not readable.",
            )
            baseline_updated_at = observed_progress.get("updated_at")
            _require(isinstance(baseline_updated_at, str) and bool(baseline_updated_at), "Baseline progress timestamp is missing.")

            baseline_range = _request(
                client, "GET", _content_url(offer_id), token=owner_token,
                headers={"Range": "bytes=0-1023"},
            )
            _require(
                baseline_range.status_code == 206
                and len(baseline_range.content) == 1024
                and baseline_range.headers.get("content-range", "").split("/")[0] == "bytes 0-1023",
                "Owner byte-range delivery failed before rollback.",
            )
            _require(_request(client, "GET", _content_url(offer_id), token=other_token).status_code == 403, "Second viewer content access was not denied.")
            _require(_request(client, "GET", _content_url(offer_id)).status_code == 401, "Unauthenticated content access was not denied.")

            opened = _request(
                client, "POST", "/api/v1/media/playback/open", token=owner_token,
                json_body={
                    "offer_id": offer_id,
                    "owner_id": PLAYBACK_OWNER_ID,
                    "encoder_id": PLAYBACK_ENCODER_ID,
                    "destination_id": PLAYBACK_DESTINATION_ID,
                },
            )
            _require(opened.status_code == 200, "Playback owner lease open failed.")
            opened_body = _json_body(opened)
            old_session_id = opened_body.get("session_id")
            old_generation = opened_body.get("generation")
            old_lease_token = opened_body.get("lease_token")
            _require(
                isinstance(old_session_id, str) and bool(old_session_id)
                and isinstance(old_generation, int) and not isinstance(old_generation, bool)
                and isinstance(old_lease_token, str) and bool(old_lease_token),
                "Playback owner lease response was incomplete.",
            )
            playing = _request(
                client, "POST", "/api/v1/media/playback/event", token=owner_token,
                json_body={
                    "session_id": old_session_id,
                    "generation": old_generation,
                    "lease_token": old_lease_token,
                    "sequence": 1,
                    "event": "playing",
                    "position_ms": BASELINE_POSITION_MS,
                },
            )
            _require(playing.status_code == 200, "Playback owner event failed.")
            _invoke_hook(fault_hook, "after_baseline", state)

        # Stop/drain the single writer and verify no Python owner remains before backup.
        _, stopped = _run_service(["stop"], root=service_root, python=service_python)
        _require(bool(stopped.get("stopped")), "Packaged service stop did not stop the managed writer.")
        state["service_running"] = False
        _require(_managed_service_pids(env_path) == [], "Python media owner remained after stop.")
        _require(not _pid_alive(old_pid), "Old Python media owner process remained after stop.")

        snapshot_dir = temp_root / "snapshots"
        snapshot_dir.mkdir(mode=0o700)
        os.chmod(snapshot_dir, 0o700)
        _, backup = _run_service(
            ["backup", "--output-dir", str(snapshot_dir)], root=service_root,
            python=service_python,
        )
        backup_path = Path(str(backup.get("backup", "")))
        _require(backup_path.is_absolute() and backup_path.is_relative_to(temp_root), "Backup path escaped the private temporary root.")
        _require_private_file(backup_path, "Media index backup")
        backup_sha256 = hashlib.sha256(backup_path.read_bytes()).hexdigest()
        backup_state = _sqlite_snapshot_state(
            backup_path, principal_scope, offer_id, work_id, edition_id,
        )
        _require(backup_state["integrity"] == "ok", "Backup integrity check failed.")
        _require(
            backup_state["progress"] is not None
            and backup_state["progress"][0] == BASELINE_POSITION_MS
            and backup_state["progress"][1] == PROGRESS_DURATION_MS
            and bool(backup_state["progress"][2]) is False,
            "Backup did not contain the baseline progress.",
        )
        _require(backup_state["active_grants"] == 1, "Backup did not contain the active playback grant.")
        _invoke_hook(fault_hook, "after_backup", state)

        # Simulate a partially written candidate state, then force a controlled
        # candidate failure.  The live candidate changes must be discarded by rollback.
        candidate_api = MediaIndex(live_index)
        authorized = candidate_api.authorize_delivery_offer(principal_scope, offer_id)
        _require(authorized is not None, "Baseline offer was not authorized before candidate mutation.")
        _, baseline_grant = authorized
        _require(candidate_api.revoke_offer_grant(principal_scope, baseline_grant.grant_id), "Candidate mutation could not revoke the baseline grant.")
        candidate_api.save_playback_progress(
            principal_scope, work_id, edition_id, CANDIDATE_POSITION_MS, PROGRESS_DURATION_MS,
        )
        candidate_progress = candidate_api.get_playback_progress(principal_scope, work_id, edition_id)
        _require(
            candidate_progress is not None
            and candidate_progress["position_ms"] == CANDIDATE_POSITION_MS
            and candidate_api.authorize_delivery_offer(principal_scope, offer_id) is None,
            "Candidate mutation did not become visible before rollback.",
        )
        _invoke_hook(fault_hook, "after_candidate_mutation", state)

        candidate_dir = temp_root / "candidate"
        candidate_dir.mkdir(mode=0o700)
        os.chmod(candidate_dir, 0o700)
        corrupt_snapshot = candidate_dir / "corrupt-candidate.sqlite"
        raw_backup = backup_path.read_bytes()
        _write_private_new_file(
            corrupt_snapshot,
            raw_backup[: min(128, max(1, len(raw_backup) // 4))],
        )
        _require_private_file(corrupt_snapshot, "Corrupt candidate snapshot")
        rejected_restore_destination = candidate_dir / "candidate-restored.sqlite"
        rejected_restore = _run_restore(
            RESTORE_SCRIPT, corrupt_snapshot, rejected_restore_destination,
        )
        _require(rejected_restore.returncode != 0, "Corrupt candidate snapshot was not rejected.")
        _require(not rejected_restore_destination.exists(), "Rejected candidate restore left a destination file.")

        corrupt_candidate_index = candidate_dir / "candidate-index.sqlite"
        _write_private_new_file(corrupt_candidate_index, b"not a sqlite media index\0" * 16)
        candidate_env = candidate_dir / "candidate.env"
        original_env_bytes = env_path.read_bytes()
        candidate_text = original_env_bytes.decode("utf-8").replace(
            f"OZMA_MEDIA_INDEX_PATH={live_index}\n",
            f"OZMA_MEDIA_INDEX_PATH={corrupt_candidate_index}\n",
            1,
        )
        _require(candidate_text != original_env_bytes.decode("utf-8"), "Could not prepare candidate environment.")
        _write_private_new_file(candidate_env, candidate_text.encode("utf-8"))
        candidate_start_code, candidate_start = _run_service(
            ["start", "--timeout", "3"], root=service_root, env_file=candidate_env,
            timeout=20, require_ok=False, python=service_python,
        )
        _require(
            candidate_start_code != 0 and candidate_start.get("ok") is not True,
            "Controlled candidate service start unexpectedly succeeded.",
        )
        _require(_managed_service_pids(candidate_env) == [], "Failed candidate service left a Python process.")
        _require(not (service_root / "run" / "controller.pid").exists(), "Failed candidate service left a PID file.")
        _invoke_hook(fault_hook, "before_restore", state)

        restored_dir = temp_root / "restored"
        restored_dir.mkdir(mode=0o700)
        os.chmod(restored_dir, 0o700)
        restored_index = restored_dir / "media-index-restored.sqlite"
        restored = _run_restore(RESTORE_SCRIPT, backup_path, restored_index)
        _require(restored.returncode == 0, "Real restore path rejected the verified baseline snapshot.")
        _require("Restored media index" in restored.stdout, "Restore path did not report a restored index.")
        _require(restored_index.is_file(), "Restore path did not create the restored index.")
        _require_private_file(restored_index, "Restored media index")
        _require(
            hashlib.sha256(backup_path.read_bytes()).hexdigest() == backup_sha256,
            "Restore modified the source snapshot.",
        )
        restored_state = _sqlite_snapshot_state(
            restored_index, principal_scope, offer_id, work_id, edition_id,
        )
        _require(restored_state["integrity"] == "ok", "Restored index integrity check failed.")
        _require(
            restored_state["progress"] is not None
            and restored_state["progress"][0] == BASELINE_POSITION_MS
            and restored_state["progress"][1] == PROGRESS_DURATION_MS
            and bool(restored_state["progress"][2]) is False,
            "Restored index did not contain the baseline progress.",
        )
        _require(restored_state["active_grants"] == 1, "Restored index did not restore the active grant.")

        _write_private_env_rewrite(
            env_path,
            replace_key="OZMA_MEDIA_INDEX_PATH",
            replacement=str(restored_index.resolve()),
            new_path=env_path,
        )
        env = _read_private_env(env_path)
        _require(env.get("OZMA_MEDIA_INDEX_PATH") == str(restored_index.resolve()), "Service environment was not rebound to the restored index.")
        _, validated = _run_service(["validate"], root=service_root, python=service_python)
        _require(bool(validated.get("ok")), "Packaged service validation failed after restore.")
        _invoke_hook(fault_hook, "after_restore", state)

        _, restarted = _run_service(["start"], root=service_root, python=service_python)
        _require(bool(restarted.get("running")), "Restored packaged Python service did not start.")
        new_pid = int(restarted.get("pid", 0))
        _require(new_pid > 1 and new_pid != old_pid, "Restored owner did not replace the stopped owner PID.")
        state["service_running"] = True
        _require(
            _managed_service_pids(env_path) == [new_pid],
            "Expected exactly one Python media owner process after restore.",
        )
        _, health_after = _run_service(["health"], root=service_root, python=service_python)
        _require(bool(health_after.get("ok")), "Restored service health check failed.")
        _invoke_hook(fault_hook, "after_restart", state)

        with _client(origin) as client:
            owner_token_after, owner_user_after = _login(client, owner_username, owner_password)
            _require(owner_user_after == principal_user_id, "Restored owner login did not match the bound principal.")
            other_token_after, other_user_after = _login(client, other_username, other_password)
            _require(other_user_after != owner_user_after, "Restored second viewer shared the owner identity.")

            old_event = _request(
                client, "POST", "/api/v1/media/playback/event", token=owner_token_after,
                json_body={
                    "session_id": old_session_id,
                    "generation": old_generation,
                    "lease_token": old_lease_token,
                    "sequence": 2,
                    "event": "paused",
                    "position_ms": BASELINE_POSITION_MS,
                },
            )
            _require(old_event.status_code == 404, "Old playback owner lease was not rejected after rollback.")
            _require(old_lease_token not in old_event.text, "Old lease token was reflected in the rejection response.")
            old_read = _request(
                client, "GET", "/api/v1/media/playback", token=owner_token_after,
                params={"session_id": old_session_id},
            )
            _require(old_read.status_code == 404, "Old playback session remained readable after rollback.")
            _require(old_lease_token not in old_read.text, "Old lease token was reflected in the read response.")

            progress_after = _get_progress(client, owner_token_after, work_id, edition_id)
            _require(progress_after.status_code == 200, "Progress read failed after rollback.")
            progress_body = _json_body(progress_after).get("progress")
            _require(
                isinstance(progress_body, dict)
                and progress_body.get("position_ms") == BASELINE_POSITION_MS
                and progress_body.get("duration_ms") == PROGRESS_DURATION_MS
                and progress_body.get("watched") is False
                and progress_body.get("updated_at") == baseline_updated_at,
                "Restored progress did not match the baseline snapshot.",
            )
            _require(_get_progress(client, other_token_after, work_id, edition_id).status_code == 403, "Second viewer progress read was not denied after rollback.")
            _require(_get_progress(client, None, work_id, edition_id).status_code == 401, "Unauthenticated progress read was not denied after rollback.")

            fresh_open = _request(
                client, "POST", "/api/v1/media/playback/open", token=owner_token_after,
                json_body={
                    "offer_id": offer_id,
                    "owner_id": PLAYBACK_OWNER_ID,
                    "encoder_id": PLAYBACK_ENCODER_ID,
                    "destination_id": PLAYBACK_DESTINATION_ID,
                },
            )
            _require(fresh_open.status_code == 200, "Fresh playback owner lease failed after rollback.")
            fresh_body = _json_body(fresh_open)
            fresh_session = fresh_body.get("session_id")
            fresh_generation = fresh_body.get("generation")
            fresh_token = fresh_body.get("lease_token")
            _require(
                fresh_generation == 1
                and fresh_session != old_session_id
                and fresh_token != old_lease_token,
                "Fresh Python owner did not start with a new process-local lease generation.",
            )
            _require(
                _request(
                    client, "POST", "/api/v1/media/playback/event", token=owner_token_after,
                    json_body={
                        "session_id": fresh_session,
                        "generation": fresh_generation,
                        "lease_token": fresh_token,
                        "sequence": 1,
                        "event": "closed",
                        "position_ms": BASELINE_POSITION_MS,
                    },
                ).status_code == 200,
                "Fresh playback owner lease could not be closed.",
            )

            owner_select_after = _select_offer(client, owner_token_after, work_id, edition_id)
            _require(owner_select_after.status_code == 200, "Owner offer selection failed after rollback.")
            _require(_select_offer(client, None, work_id, edition_id).status_code == 401, "Unauthenticated offer selection was not denied after rollback.")
            _require(_select_offer(client, other_token_after, work_id, edition_id).status_code == 403, "Second viewer offer selection was not denied after rollback.")
            range_after = _request(
                client, "GET", _content_url(offer_id), token=owner_token_after,
                headers={"Range": "bytes=0-1023"},
            )
            _require(
                range_after.status_code == 206
                and len(range_after.content) == 1024
                and range_after.headers.get("content-range", "").split("/")[0] == "bytes 0-1023",
                "Restored owner byte-range delivery failed.",
            )
            full_after = _request(client, "GET", _content_url(offer_id), token=owner_token_after)
            _require(
                full_after.status_code == 200
                and hashlib.sha256(full_after.content).hexdigest() == clip_sha256,
                "Restored media bytes did not match the generated clip.",
            )
            _require(_request(client, "GET", _content_url(offer_id), token=other_token_after).status_code == 403, "Second viewer content access was not denied after rollback.")
            _require(_request(client, "GET", _content_url(offer_id)).status_code == 401, "Unauthenticated content access was not denied after rollback.")

            restored_api = MediaIndex(restored_index)
            active_authorization = restored_api.authorize_delivery_offer(principal_scope, offer_id)
            _require(active_authorization is not None, "Restored offer was not active before revocation check.")
            _, restored_grant = active_authorization
            _require(restored_api.revoke_offer_grant(principal_scope, restored_grant.grant_id), "Grant revocation failed on restored index.")
            _require(_select_offer(client, owner_token_after, work_id, edition_id).status_code == 404, "Revoked grant still selected an offer.")
            _require(_request(client, "GET", _content_url(offer_id), token=owner_token_after).status_code == 404, "Revoked grant still delivered content.")
            _require(_save_progress(client, owner_token_after, offer_id, BASELINE_POSITION_MS, PROGRESS_DURATION_MS).status_code == 404, "Revoked grant still accepted progress writes.")
            retained = _get_progress(client, owner_token_after, work_id, edition_id)
            _require(
                retained.status_code == 200
                and _json_body(retained).get("progress", {}).get("position_ms") == BASELINE_POSITION_MS,
                "Progress read was not retained after grant revocation.",
            )
            _require(
                _request(
                    client, "POST", "/api/v1/media/playback/open", token=owner_token_after,
                    json_body={
                        "offer_id": offer_id,
                        "owner_id": PLAYBACK_OWNER_ID,
                        "encoder_id": PLAYBACK_ENCODER_ID,
                        "destination_id": PLAYBACK_DESTINATION_ID,
                    },
                ).status_code == 404,
                "Revoked grant still opened a playback owner lease.",
            )

        _require(hashlib.sha256(clip_path.read_bytes()).hexdigest() == clip_sha256, "Generated clip changed during rollback rehearsal.")
        _require(
            not any(key.startswith("OZMA_JELLYFIN_") for key in _read_private_env(env_path)),
            "Provider settings appeared in the service environment.",
        )

        report = {
            "schema": REPORT_SCHEMA,
            "ok": True,
            "scope": SCOPE_LABEL,
            "rust_cutover_signoff": False,
            "python_single_owner": True,
            "live_calls": False,
            "provider_configured": False,
            "generated_clip_sha256": clip_sha256,
            "generated_clip_bytes": clip_size,
            "baseline_progress_ms": BASELINE_POSITION_MS,
            "candidate_progress_ms": CANDIDATE_POSITION_MS,
            "restored_progress_ms": progress_body["position_ms"],
            "restored_duration_ms": progress_body["duration_ms"],
            "restored_progress_watched": progress_body["watched"],
            "restored_progress_timestamp_preserved": True,
            "single_python_owner_before": 1,
            "single_python_owner_after": 1,
            "old_pid_replaced": new_pid != old_pid,
            "backup_integrity": backup_state["integrity"],
            "backup_progress_ms": backup_state["progress"][0],
            "backup_active_grants": backup_state["active_grants"],
            "backup_mode": "0600",
            "controlled_candidate_failure": True,
            "candidate_snapshot_restore_rejected": True,
            "candidate_service_start_rejected": True,
            "candidate_state_present_before_rollback": True,
            "candidate_state_absent_after_rollback": True,
            "restore_tool": "scripts/media_migration_restore.py",
            "restore_integrity": restored_state["integrity"],
            "restore_destination_private": True,
            "old_lease_event_status": old_event.status_code,
            "old_lease_read_status": old_read.status_code,
            "old_lease_value_not_reflected": True,
            "fresh_owner_lease_opened": True,
            "fresh_owner_lease_generation": fresh_generation,
            "grant_boundaries": {
                "owner_allowed": True,
                "unauthenticated_denied": True,
                "second_viewer_denied": True,
                "revoked_grant_denied": True,
                "revoked_grant_progress_read_retained": True,
            },
            "checks": {
                "packaged_service_started": True,
                "authenticated_progress_written": True,
                "writer_stopped_and_drained": True,
                "sqlite_backup_verified": True,
                "candidate_failure_contained": True,
                "restore_path_verified": True,
                "single_python_owner_restored": True,
                "old_lease_rejected": True,
                "progress_restored": True,
                "grant_boundaries_verified": True,
                "media_bytes_unchanged": True,
            },
        }
    finally:
        cleanup = _stop_managed_service(
            service_root,
            state.get("env_file") if isinstance(state.get("env_file"), Path) else None,
            python=state.get("service_python", sys.executable)
            if isinstance(state.get("service_python"), str) else sys.executable,
        )
        try:
            shutil.rmtree(temp_root)
        except OSError:
            cleanup["temporary_root_removed"] = False
        else:
            cleanup["temporary_root_removed"] = not temp_root.exists()
        cleanup["cleanup_ok"] = bool(
            cleanup.get("stop_ok")
            and not cleanup.get("remaining_pids")
            and cleanup.get("temporary_root_removed")
        )
    if report is not None:
        report["cleanup"] = cleanup
    _require(report is not None, "Rollback rehearsal did not produce a report.")
    _require(bool(cleanup.get("cleanup_ok")), "Rollback rehearsal cleanup was incomplete.")
    return report


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--tmp-parent",
        default=None,
        help="existing directory under which the private temporary root is created",
    )
    args = parser.parse_args(argv)
    try:
        report = run_rehearsal(tmp_parent=args.tmp_parent)
    except Exception as exc:  # noqa: BLE001 - keep errors sanitized
        print(json.dumps({
            "ok": False,
            "schema": REPORT_SCHEMA,
            "scope": SCOPE_LABEL,
            "rust_cutover_signoff": False,
            "error": f"{type(exc).__name__}: {str(exc)[:300]}",
        }, sort_keys=True))
        return 1
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
