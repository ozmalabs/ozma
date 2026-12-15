#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""C0: replay synthetic core session lifecycles against a controller.

G-core (docs/controller-capability-migration-plan.md, Lane C) compares a
synthetic session lifecycle (register, heartbeat, focus switch, token
rotation, restart) between the Python-only controller and the Rust core plus
legacy. This harness records the Python baseline and replays the same
scenarios against a candidate.

Targets
-------
``python`` (default)
    Builds the Python controller in-process with ``api.build_app`` on a fresh
    temporary state directory, the way ``scripts/gen-controller-openapi.py``
    and the unit tests do. The real controller state, the running controller
    and port 7380 are never touched. Every ``OZMA_*`` environment variable is
    removed before the controller modules are imported. A restart drops the
    app, ``AppState``, ``UserManager`` and ``ScenarioManager`` and rebuilds
    them on the same state directory, following the core part of
    ``controller/main.py`` (auth config, admin-password migration to a user,
    persistent JWT key, ``ScenarioManager.start``).

``--target-config FILE``
    Drives an HTTP base URL (for the Rust core). See
    ``docs/controller-migration/core-replay/README.md`` for the file format:
    per profile a ``base_url`` plus optional ``reset_cmd``, ``restart_cmd``,
    ``internal_cmd``, ``state_export_cmd`` and ``events_token``.

Records
-------
Each scenario produces one JSON record: for every step the request, the
response, the events emitted while the step ran and the persisted state files
(only when they changed). Records are normalised (see ``Normaliser`` and the
README) so two runs are byte-identical.

Usage
-----
    python3 tools/controller_migration/core_replay.py --record
    python3 tools/controller_migration/core_replay.py --check
    python3 tools/controller_migration/core_replay.py --repeat 2
    python3 tools/controller_migration/core_replay.py --coverage
    python3 tools/controller_migration/core_replay.py --target-config t.json --out /tmp/cand
"""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import copy
import difflib
import hashlib
import io
import json
import logging
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any

# Do not leave .pyc files in the checkout (controller/ and tools/ are shared
# with other work in progress).
sys.dont_write_bytecode = True

TOOLS = Path(__file__).resolve().parent
REPO = TOOLS.parents[1]
CONTROLLER = REPO / "controller"
REPLAY_DIR = REPO / "docs" / "controller-migration" / "core-replay"
SCENARIO_DIR = REPLAY_DIR / "scenarios"
BASELINE_DIR = REPLAY_DIR / "baseline"
PROVENANCE = BASELINE_DIR / "provenance.json"
CORE_JSON = REPO / "capabilities" / "core" / "core.json"
CAPABILITY_MAP_JSON = REPO / "docs" / "controller-migration" / "capability-map.json"

sys.path.insert(0, str(TOOLS))
import capability_map  # noqa: E402  (inventory helpers shared with A1-A3)

RECORD_FORMAT = 1

# Controller fixtures. A candidate target must be started with the same
# configuration for each profile it serves (README, "Profiles").
PROFILES: dict[str, dict[str, Any]] = {
    "open": {
        "auth_enabled": False,
        "admin_password": "",
        "node_api_token": "",
    },
    "auth": {
        "auth_enabled": True,
        "admin_password": "replay-admin-password-0",
        "node_api_token": "",
    },
    "auth-fallback": {
        "auth_enabled": True,
        "admin_password": "replay-admin-password-0",
        "node_api_token": "replay-global-node-token-0",
    },
}

# Files in the state directory that belong to capabilities, not the core.
# Only their presence and mode are recorded.
NON_CORE_FILES = {
    "mesh_network.json": "mesh-connect state written by build_app; random ULA prefix",
}
KEY_FILES = {"controller-jwt.key", "controller-master.key"}


# ─────────────────────────────────────────────────────────────────────────────
# Normalisation
# ─────────────────────────────────────────────────────────────────────────────

# Numeric values under these keys are clock readings (time.time() or
# time.monotonic()). Zero and null stay literal so "unset" is visible.
TIME_KEYS = {"last_seen", "updated_at", "created_at", "timestamp", "iat", "exp",
             "expires_at", "started_at"}
# String values under these keys are secrets.
SECRET_KEYS = {"token", "node_enrollment_token", "api_token", "password_hash",
               "credential", "access_token", "refresh_token"}
# Lists under these keys are sets; Python builds some of them with set union.
UNORDERED_KEYS = {"capabilities"}

UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
JWT_RE = re.compile(r"eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+")
ARGON_RE = re.compile(r"\$argon2id\$v=19\$m=\d+,t=\d+,p=\d+\$[A-Za-z0-9+/]+\$[A-Za-z0-9+/]+")
PYDANTIC_URL_RE = re.compile(r"https://errors\.pydantic\.dev/[^\s\"']+")


class Normaliser:
    """Replace run-specific values with stable placeholders.

    Rules, in order (README "Normalisation"):

    N1  A value captured by a step (``capture``) or declared in the scenario
        ``vars`` becomes ``<var:NAME>``, also inside longer strings
        (``Bearer <var:x>``, ``?token=<var:x>``).
    N2  JWTs become ``<jwt:N>``.
    N3  Argon2id PHC strings become ``<argon2id:N>``.
    N4  Other non-empty strings under a secret key become ``<secret:N>``.
    N5  UUIDs become ``<uuid:N>``.
    N6  Non-zero numbers under a time key K become ``<time:K:N>``, numbered
        per key, so equal readings under the same key share a label but
        readings under different keys are never merged.
    N7  Lists under ``capabilities`` are sorted.
    N8  Pydantic documentation URLs become ``<pydantic-doc-url>``.

    ``N`` numbers each distinct raw value in order of first appearance while
    walking the record (steps in order, dict keys sorted), so equality
    between values is preserved: a heartbeat that changes ``last_seen`` gets
    a new ``<time:last_seen:N>``; the same token in a response and in
    ``node_tokens.json`` gets the same label.
    """

    def __init__(self, named: dict[str, Any]) -> None:
        self.labels: dict[str, str] = {}
        self.counters: dict[str, int] = {}
        self.subs: list[tuple[str, str]] = []
        for name in sorted(named):
            value = named[name]
            if isinstance(value, str) and value and value not in self.labels:
                self._add(value, f"<var:{name}>")

    def _add(self, raw: str, label: str) -> str:
        self.labels[raw] = label
        if len(raw) >= 8 and not label.startswith("<time:"):
            self.subs.append((raw, label))
            self.subs.sort(key=lambda item: -len(item[0]))
        return label

    def label(self, cls: str, raw: str) -> str:
        if raw in self.labels:
            return self.labels[raw]
        self.counters[cls] = self.counters.get(cls, 0) + 1
        return self._add(raw, f"<{cls}:{self.counters[cls]}>")

    def norm(self, obj: Any, key: str | None = None) -> Any:
        if isinstance(obj, dict):
            return {str(k): self.norm(obj[k], str(k)) for k in sorted(obj, key=str)}
        if isinstance(obj, list):
            items = [self.norm(item, key) for item in obj]
            if key in UNORDERED_KEYS and all(isinstance(i, str) for i in items):
                items = sorted(items)
            return items
        if isinstance(obj, bool) or obj is None:
            return obj
        if isinstance(obj, (int, float)):
            if key in TIME_KEYS and obj != 0:
                # Per-key classes: two different clocks read back to back
                # (users.created_at/last_seen) may or may not be equal.
                return self.label(f"time:{key}", f"{key}\x00{float(obj)!r}")
            return obj
        if isinstance(obj, str):
            return self.norm_str(obj, key)
        return obj

    def norm_str(self, text: str, key: str | None) -> str:
        if text in self.labels:
            return self.labels[text]
        for raw, lab in self.subs:
            if raw in text:
                text = text.replace(raw, lab)
        if JWT_RE.fullmatch(text):
            return self.label("jwt", text)
        if ARGON_RE.fullmatch(text):
            return self.label("argon2id", text)
        if key in SECRET_KEYS and text and not text.startswith("<"):
            return self.label("secret", text)
        text = JWT_RE.sub(lambda m: self.label("jwt", m.group(0)), text)
        text = ARGON_RE.sub(lambda m: self.label("argon2id", m.group(0)), text)
        text = UUID_RE.sub(lambda m: self.label("uuid", m.group(0)), text)
        text = PYDANTIC_URL_RE.sub("<pydantic-doc-url>", text)
        return text


def dump(obj: Any) -> str:
    return json.dumps(obj, indent=2, sort_keys=True, ensure_ascii=False) + "\n"


# ─────────────────────────────────────────────────────────────────────────────
# Targets
# ─────────────────────────────────────────────────────────────────────────────

class TargetError(RuntimeError):
    pass


def _response_record(status: int, content_type: str, raw: bytes) -> dict[str, Any]:
    ctype = (content_type or "").split(";")[0].strip()
    record: dict[str, Any] = {"status": status, "content_type": ctype}
    if ctype == "application/json":
        try:
            record["body"] = json.loads(raw.decode("utf-8"))
            return record
        except (UnicodeDecodeError, json.JSONDecodeError):
            pass
    text = raw.decode("utf-8", "replace")
    record["text"] = text if len(text) <= 2048 else text[:2048] + "...<truncated>"
    return record


def _read_state_dir(root: Path) -> dict[str, Any]:
    files: dict[str, Any] = {}
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        rel = path.relative_to(root).as_posix()
        mode = f"{path.stat().st_mode & 0o777:04o}"
        entry: dict[str, Any] = {"mode": mode}
        if rel in NON_CORE_FILES:
            entry = {"ignored": NON_CORE_FILES[rel]}
        elif path.name in KEY_FILES:
            entry["redacted"] = "key material"
        elif path.name.endswith(".lock"):
            entry["lock"] = True
        else:
            raw = path.read_bytes()
            try:
                entry["json"] = json.loads(raw.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                entry["text"] = raw.decode("utf-8", "replace")
        files[rel] = entry
    return files


class PythonTarget:
    """The Python controller built in-process on a temporary state directory."""

    kind = "python"

    def __init__(self) -> None:
        self._mods: dict[str, Any] | None = None
        self.state_dir: Path | None = None
        self._prev_cwd: Path | None = None

    # Import once per process, after stripping OZMA_* so nothing points at the
    # real controller state (token store, users, keys, master key).
    def _import(self) -> dict[str, Any]:
        if self._mods is not None:
            return self._mods
        for name in list(os.environ):
            if name.startswith("OZMA_"):
                del os.environ[name]
        os.environ["OZMA_NODE_TOKEN_STORE"] = "/nonexistent/ozma-core-replay/node_tokens.json"
        for p in (str(REPO), str(CONTROLLER)):
            if p not in sys.path:
                sys.path.insert(0, p)
        logging.disable(logging.CRITICAL)
        import warnings
        warnings.filterwarnings("ignore")
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            import mesh_network
            from api import build_app
            from auth import AuthConfig, hash_password, load_jwt_keypair
            from fastapi.testclient import TestClient
            from scenarios import ScenarioManager
            from state import AppState
            from users import UserManager
        self._mods = dict(
            mesh_network=mesh_network, build_app=build_app, AuthConfig=AuthConfig,
            hash_password=hash_password, load_jwt_keypair=load_jwt_keypair,
            TestClient=TestClient, ScenarioManager=ScenarioManager, AppState=AppState,
            UserManager=UserManager,
        )
        return self._mods

    def start(self, profile: str) -> list[dict]:
        m = self._import()
        self.profile = PROFILES[profile]
        # File modes are recorded; files written without an explicit mode
        # (nodes_meta.json, scenarios.json) follow the umask, so fix it.
        os.umask(0o022)
        self.state_dir = Path(tempfile.mkdtemp(prefix="ozma-core-replay-"))
        self._prev_cwd = Path.cwd()
        # AppState writes nodes_meta.json relative to the process cwd.
        os.chdir(self.state_dir)
        # The admin password hash is computed once per run, as an operator
        # would configure OZMA_AUTH_PASSWORD once.
        pw = self.profile["admin_password"]
        self._password_hash = m["hash_password"](pw) if (pw and self.profile["auth_enabled"]) else ""
        return self._boot()

    def _boot(self) -> list[dict]:
        m = self._mods
        assert m is not None and self.state_dir is not None
        sd = self.state_dir
        m["mesh_network"].CONFIG_PATH = sd / "mesh_network.json"
        with contextlib.redirect_stdout(io.StringIO()):
            state = m["AppState"](node_token_store_path=sd / "node_tokens.json")
            state.node_api_token = self.profile["node_api_token"]
            jwt_keypair = m["load_jwt_keypair"](
                sd / "controller-jwt.key", master_key_path=sd / "controller-master.key")
            scenarios = m["ScenarioManager"](sd / "scenarios.json", state)
            auth_cfg = m["AuthConfig"](enabled=self.profile["auth_enabled"])
            if self._password_hash:
                auth_cfg.password_hash = self._password_hash
            users = m["UserManager"](sd / "users.json")
            # main.py: migrate the single-admin password to a user on first run.
            if auth_cfg.enabled and not users.has_users() and auth_cfg.password_hash:
                users.create_user_with_hash(
                    username="admin", display_name="Admin",
                    password_hash=auth_cfg.password_hash, role="owner")
            state.user_manager = users

            async def _start_scenarios() -> None:
                await scenarios.start()
                if scenarios._watch_task is not None:
                    scenarios._watch_task.cancel()
            asyncio.run(_start_scenarios())
            app = m["build_app"](
                state, scenarios, auth_config=auth_cfg, user_manager=users,
                node_api_token=self.profile["node_api_token"], jwt_keypair=jwt_keypair)
        self.state, self.scenarios, self.app = state, scenarios, app
        # No lifespan: the event pump is not started, so every event stays in
        # state.events and is drained after each step.
        self.client = m["TestClient"](app, raise_server_exceptions=False)
        return self.events()

    def restart(self) -> list[dict]:
        pending = self.events()
        self.client.close()
        del self.client, self.app, self.state, self.scenarios
        return pending + self._boot()

    def stop(self) -> None:
        with contextlib.suppress(Exception):
            self.client.close()
        if self._prev_cwd is not None:
            os.chdir(self._prev_cwd)
        if self.state_dir is not None:
            shutil.rmtree(self.state_dir, ignore_errors=True)
        self.state_dir = None

    def request(self, method: str, path: str, *, query: dict | None, headers: dict,
                body: Any, has_body: bool, raw: str | None) -> dict[str, Any]:
        kwargs: dict[str, Any] = {"params": query or None, "headers": headers}
        if raw is not None:
            kwargs["content"] = raw.encode()
        elif has_body:
            kwargs["json"] = body
        r = self.client.request(method, path, **kwargs)
        return _response_record(r.status_code, r.headers.get("content-type", ""), r.content)

    def ws(self, path: str, query: dict | None) -> dict[str, Any]:
        from starlette.websockets import WebSocketDisconnect
        url = path
        if query:
            from urllib.parse import urlencode
            url += "?" + urlencode(query)
        try:
            with self.client.websocket_connect(url) as conn:
                first = conn.receive_text()
                return {"accepted": True, "first_frame": json.loads(first)}
        except WebSocketDisconnect as exc:
            return {"accepted": False, "close_code": exc.code}

    def events(self) -> list[dict]:
        out = []
        q = self.state.events if hasattr(self, "state") else None
        while q is not None and not q.empty():
            out.append(q.get_nowait())
        return out

    def internal(self, op: str, args: dict[str, Any]) -> dict[str, Any]:
        if op == "nodes_remove":
            present = args["node_id"] in self.state.nodes
            asyncio.run(self.state.remove_node(
                args["node_id"], forget_token=bool(args.get("forget_token", False))))
            return {"ok": True, "was_present": present}
        raise TargetError(f"unknown internal op {op}")

    def state_files(self) -> dict[str, Any] | None:
        assert self.state_dir is not None
        return _read_state_dir(self.state_dir)


class HttpTarget:
    """A controller reached over HTTP (the Rust core plus legacy)."""

    kind = "http"

    def __init__(self, config: dict[str, Any]) -> None:
        self.config = config
        self._events: list[dict] = []
        self._lock = threading.Lock()
        self._sub_thread: threading.Thread | None = None
        self._sub_stop: threading.Event | None = None

    def _run(self, key: str, stdin: str | None = None) -> str:
        cmd = self.cfg.get(key)
        if not cmd:
            raise TargetError(f"target profile has no {key}")
        env = dict(os.environ, OZMA_REPLAY_PROFILE=self.profile_name)
        proc = subprocess.run(cmd, shell=True, input=stdin, capture_output=True,
                              text=True, env=env, timeout=300)
        if proc.returncode != 0:
            raise TargetError(f"{key} failed ({proc.returncode}): {proc.stderr.strip()[-500:]}")
        return proc.stdout

    def _wait_ready(self) -> None:
        import httpx
        deadline = time.time() + float(self.cfg.get("ready_timeout", 60))
        while time.time() < deadline:
            try:
                if httpx.get(self.base + "/health", timeout=2).status_code == 200:
                    return
            except httpx.HTTPError:
                pass
            time.sleep(0.25)
        raise TargetError(f"{self.base}/health not ready")

    def start(self, profile: str) -> list[dict]:
        import httpx
        self.profile_name = profile
        if profile not in self.config.get("profiles", {}):
            raise TargetError(f"target config has no profile {profile!r}")
        self.cfg = self.config["profiles"][profile]
        self.base = self.cfg["base_url"].rstrip("/")
        if self.cfg.get("reset_cmd"):
            self._run("reset_cmd")
        self._wait_ready()
        self.client = httpx.Client(base_url=self.base, timeout=float(self.cfg.get("timeout", 10)))
        self._start_subscriber()
        return self.events()

    def restart(self) -> list[dict]:
        pending = self.events()
        self._stop_subscriber()
        self._run("restart_cmd")
        self._wait_ready()
        self._start_subscriber()
        return pending + self.events()

    def stop(self) -> None:
        self._stop_subscriber()
        with contextlib.suppress(Exception):
            self.client.close()

    def request(self, method: str, path: str, *, query: dict | None, headers: dict,
                body: Any, has_body: bool, raw: str | None) -> dict[str, Any]:
        kwargs: dict[str, Any] = {"params": query or None, "headers": headers}
        if raw is not None:
            kwargs["content"] = raw.encode()
        elif has_body:
            kwargs["json"] = body
        r = self.client.request(method, path, **kwargs)
        return _response_record(r.status_code, r.headers.get("content-type", ""), r.content)

    def _ws_url(self, path: str, query: dict | None) -> str:
        from urllib.parse import urlencode
        url = ("ws" + self.base[4:] if self.base.startswith("http") else self.base) + path
        return url + ("?" + urlencode(query) if query else "")

    def ws(self, path: str, query: dict | None) -> dict[str, Any]:
        import websockets

        async def go() -> dict[str, Any]:
            try:
                async with websockets.connect(self._ws_url(path, query), open_timeout=5) as conn:
                    first = await asyncio.wait_for(conn.recv(), 5)
                    return {"accepted": True, "first_frame": json.loads(first)}
            except websockets.exceptions.InvalidStatusCode:
                return {"accepted": False, "close_code": None}
            except websockets.exceptions.ConnectionClosed as exc:
                return {"accepted": False, "close_code": exc.code}
        return asyncio.run(go())

    def _start_subscriber(self) -> None:
        token = self.cfg.get("events_token")
        if PROFILES[self.profile_name]["auth_enabled"] and not token:
            self._sub_thread = None
            return
        import websockets
        stop = threading.Event()
        ready = threading.Event()
        url = self._ws_url("/api/v1/events", {"token": token} if token else None)

        def run() -> None:
            async def go() -> None:
                async with websockets.connect(url, open_timeout=5) as conn:
                    await conn.recv()  # snapshot
                    ready.set()
                    while not stop.is_set():
                        try:
                            frame = await asyncio.wait_for(conn.recv(), 0.1)
                        except asyncio.TimeoutError:
                            continue
                        with self._lock:
                            self._events.append(json.loads(frame))
            with contextlib.suppress(Exception):
                asyncio.run(go())
            ready.set()

        self._sub_stop = stop
        self._sub_thread = threading.Thread(target=run, daemon=True)
        self._sub_thread.start()
        ready.wait(10)

    def _stop_subscriber(self) -> None:
        if self._sub_thread is not None and self._sub_stop is not None:
            self._sub_stop.set()
            self._sub_thread.join(5)
        self._sub_thread = None

    def events(self) -> list[dict] | None:
        if self._sub_thread is None:
            return None
        time.sleep(float(self.cfg.get("event_settle_seconds", 0.3)))
        with self._lock:
            out, self._events = self._events, []
        return out

    def internal(self, op: str, args: dict[str, Any]) -> dict[str, Any]:
        out = self._run("internal_cmd", json.dumps({"op": op, **args}))
        return json.loads(out) if out.strip() else {}

    def state_files(self) -> dict[str, Any] | None:
        if self.cfg.get("state_export_cmd"):
            return json.loads(self._run("state_export_cmd"))
        if self.cfg.get("state_dir"):
            return _read_state_dir(Path(self.cfg["state_dir"]))
        return None


# ─────────────────────────────────────────────────────────────────────────────
# Scenario runner
# ─────────────────────────────────────────────────────────────────────────────

VAR_RE = re.compile(r"\$\{([A-Za-z0-9_]+)\}")


def _subst(obj: Any, env: dict[str, Any]) -> Any:
    if isinstance(obj, str):
        whole = VAR_RE.fullmatch(obj)
        if whole and not isinstance(env.get(whole.group(1)), str) and whole.group(1) in env:
            return env[whole.group(1)]
        return VAR_RE.sub(lambda m: str(env[m.group(1)]) if m.group(1) in env else m.group(0), obj)
    if isinstance(obj, dict):
        return {k: _subst(v, env) for k, v in obj.items()}
    if isinstance(obj, list):
        return [_subst(v, env) for v in obj]
    return obj


def _extract(record: dict[str, Any], dotted: str) -> Any:
    cur: Any = record
    for part in dotted.split("."):
        if isinstance(cur, dict) and part in cur:
            cur = cur[part]
        elif isinstance(cur, list) and part.isdigit() and int(part) < len(cur):
            cur = cur[int(part)]
        else:
            return None
    return cur


def load_wire() -> dict[str, Any]:
    path = SCENARIO_DIR / "_node_wire.json"
    return json.loads(path.read_text())["bodies"] if path.exists() else {}


def _apply_body_ref(step: dict[str, Any], wire: dict[str, Any]) -> dict[str, Any]:
    """Expand ``body_ref`` (a body from _node_wire.json) plus ``body_patch``.

    Patch keys with a null value are removed from the body.
    """
    if "body_ref" not in step:
        return step
    step = dict(step)
    body = copy.deepcopy(wire[step.pop("body_ref")])
    for key, value in (step.pop("body_patch", None) or {}).items():
        if value is None:
            body.pop(key, None)
        else:
            body[key] = value
    step["json"] = body
    return step


def load_scenarios(names: list[str] | None = None) -> list[dict[str, Any]]:
    out = []
    for path in sorted(SCENARIO_DIR.glob("*.json")):
        if path.name.startswith("_"):
            continue
        data = json.loads(path.read_text())
        data["_file"] = path.name
        if names and data["name"] not in names and path.stem not in names:
            continue
        out.append(data)
    if names and len(out) != len(set(names)):
        found = {s["name"] for s in out} | {Path(s["_file"]).stem for s in out}
        missing = [n for n in names if n not in found]
        if missing:
            raise SystemExit(f"unknown scenario(s): {', '.join(missing)}")
    return out


def run_scenario(target: Any, scenario: dict[str, Any]) -> tuple[dict[str, Any], list[dict]]:
    """Run one scenario; return the normalised record and the raw route hits."""
    env: dict[str, Any] = dict(scenario.get("vars", {}))
    captured: set[str] = set()
    hits: list[dict] = []
    steps_out: list[dict[str, Any]] = []
    profile = scenario["profile"]
    wire = load_wire()
    boot_events = target.start(profile)
    prev_state = target.state_files()
    record: dict[str, Any] = {
        "format": RECORD_FORMAT,
        "scenario": scenario["name"],
        "description": scenario.get("description", ""),
        "profile": profile,
        "profile_config": PROFILES[profile],
        "boot": {"events": boot_events, "state": prev_state},
    }
    try:
        for index, raw_step in enumerate(scenario["steps"], 1):
            raw_step = _apply_body_ref(raw_step, wire)
            step = _subst(copy.deepcopy(raw_step), env)
            kind = step.get("do", "http")
            out: dict[str, Any] = {"index": index, "name": step["name"], "do": kind}
            for key in ("defect", "note"):
                if key in raw_step:
                    out[key] = raw_step[key]
            if kind == "login":
                step = {**step, "method": "POST", "path": "/api/v1/auth/token",
                        "json": {k: step[k] for k in ("username", "password") if k in step},
                        "capture": {step["as"]: "body.token"} if step.get("as") else {}}
                kind = "http"
            if kind == "http":
                headers = dict(step.get("headers", {}))
                auth = step.get("auth")
                if auth:
                    headers["Authorization"] = f"Bearer {env.get(auth, auth)}"
                has_body = "json" in step
                request = {"method": step["method"], "path": step["path"]}
                if step.get("query"):
                    request["query"] = step["query"]
                if headers:
                    request["headers"] = headers
                if has_body:
                    request["json"] = step["json"]
                if "raw" in step:
                    request["raw"] = step["raw"]
                response = target.request(step["method"], step["path"], query=step.get("query"),
                                          headers=headers, body=step.get("json"),
                                          has_body=has_body, raw=step.get("raw"))
                out["request"], out["response"] = request, response
                hits.append({"kind": "http", "method": step["method"], "path": step["path"],
                             "status": response["status"]})
            elif kind == "ws":
                query = dict(step.get("query", {}))
                if step.get("auth"):
                    query["token"] = env.get(step["auth"], step["auth"])
                out["request"] = {"path": step["path"], **({"query": query} if query else {})}
                response = target.ws(step["path"], query or None)
                out["response"] = response
                hits.append({"kind": "ws", "method": "GET", "path": step["path"],
                             "status": 101 if response.get("accepted") else 0})
            elif kind == "restart":
                response = {"restarted": True}
                out["response"] = response
                out["pending_and_boot_events"] = target.restart()
            elif kind == "internal":
                args = {k: v for k, v in step.items() if k not in ("name", "do", "op", "expect",
                                                                    "defect", "note")}
                out["request"] = {"op": step["op"], **args}
                response = target.internal(step["op"], args)
                out["response"] = response
            else:
                raise SystemExit(f"{scenario['name']} step {index}: unknown do {kind!r}")

            for var, dotted in (step.get("capture") or {}).items():
                value = _extract(response, dotted)
                env[var] = value
                captured.add(var)
                out.setdefault("captured", {})[var] = value is not None

            expect = raw_step.get("expect")
            if expect is not None:
                ok = all(_extract(response, k) == v for k, v in expect.items())
                out["expect"] = expect
                out["expect_ok"] = ok

            out["events"] = target.events()
            state = target.state_files()
            out["state"] = state if state != prev_state else "unchanged"
            prev_state = state
            steps_out.append(out)
    finally:
        target.stop()
    record["steps"] = steps_out
    # Only values captured from responses get <var:NAME> labels; scenario
    # constants (node ids, supplied tokens) stay literal.
    named = {k: v for k, v in env.items() if k in captured and isinstance(v, str)}
    return Normaliser(named).norm(record), hits


# ─────────────────────────────────────────────────────────────────────────────
# Coverage against the core route table (A3/A4 core.json)
# ─────────────────────────────────────────────────────────────────────────────

# Core reserved-route ids (core.json ``reserved_routes``) in the categories
# C0 must exercise.
def route_category(route_id: str) -> str | None:
    if route_id.startswith("nodes.node_id.token"):
        return "tokens"
    if route_id == "nodes.node_id.activate":
        return "focus"
    if route_id == "nodes" or route_id.startswith("nodes."):
        return "nodes"
    if route_id in {"users", "auth.token"} or route_id.startswith("users."):
        return "users/auth"
    if route_id in {"status", "health", "events", "supervisor.status"}:
        return "status"
    return None


def _template_re(path: str) -> re.Pattern[str]:
    parts = re.split(r"(\{[^}]+\})", path)
    return re.compile("^" + "".join("[^/]+" if p.startswith("{") else re.escape(p)
                                    for p in parts) + "$")


def core_reserved_routes() -> list[dict[str, Any]]:
    """The core's reserved routes, one entry per path with all its methods.

    Uses ``reserved_routes`` ({id, path, methods}) and adds the per-method
    scope from ``routes`` (``scope``, or ``auth: none`` for public routes).
    """
    core = json.loads(CORE_JSON.read_text())
    scopes: dict[tuple[str, str], str] = {}
    for r in core.get("routes", []):
        path = r.get("path", r.get("prefix"))
        scope = r.get("scope") or ("public" if r.get("auth") == "none" else None)
        for m in r.get("methods", []):
            scopes[(path, m)] = scope
    out = []
    for r in core["reserved_routes"]:
        out.append({"id": r["id"], "path": r["path"], "methods": list(r["methods"]),
                    "scopes": {m: scopes.get((r["path"], m)) for m in r["methods"]}})
    return out


def coverage(hits: list[dict]) -> dict[str, Any]:
    routes = core_reserved_routes()
    compiled = [(r, _template_re(r["path"])) for r in routes]

    # Prefer the most specific template (fewest parameters) when several match.
    def match(method: str, path: str) -> dict | None:
        cands = [r for r, rx in compiled if rx.match(path) and method in r["methods"]]
        cands.sort(key=lambda r: (r["path"].count("{"), -len(r["path"])))
        return cands[0] if cands else None

    seen: dict[str, dict[str, set]] = {}
    for hit in hits:
        method = hit["method"]
        r = match(method, hit["path"])
        if r is None:
            continue
        seen.setdefault(r["id"], {}).setdefault(method, set()).add(hit["status"])
    report: dict[str, Any] = {"source": "capabilities/core/core.json reserved_routes",
                              "in_scope": [], "out_of_scope": []}
    for r in routes:
        cat = route_category(r["id"])
        entry = {
            "id": r["id"], "path": r["path"], "scopes": r["scopes"],
            "methods": {m: sorted(seen.get(r["id"], {}).get(m, set())) for m in r["methods"]},
        }
        entry["exercised"] = all(entry["methods"][m] for m in r["methods"])
        if cat:
            entry["category"] = cat
            report["in_scope"].append(entry)
        else:
            report["out_of_scope"].append(entry)
    return report


# ─────────────────────────────────────────────────────────────────────────────
# Provenance
# ─────────────────────────────────────────────────────────────────────────────

def provenance(scenarios: list[dict[str, Any]]) -> dict[str, Any]:
    inv = capability_map.inventory()
    core = json.loads(CORE_JSON.read_text())
    import fastapi
    import pydantic
    import starlette
    return {
        "a3_inventory_sha256": core.get("a3_inventory_sha256"),
        "capability_map_inventory_sha256":
            json.loads(CAPABILITY_MAP_JSON.read_text())["inventory"]["controller_inventory_sha256"],
        "controller_inventory_sha256": inv["controller_inventory_sha256"],
        "controller_files": inv["controller_files"],
        "inventory_method": inv["inventory_method"],
        "core_json_sha256": capability_map.sha256_file(CORE_JSON),
        "harness_sha256": capability_map.sha256_file(Path(__file__).resolve()),
        "scenario_sha256": {p.name: capability_map.sha256_file(p)
                            for p in sorted(SCENARIO_DIR.glob("*.json"))},
        "python_versions": {
            "python": ".".join(map(str, sys.version_info[:3])),
            "fastapi": fastapi.__version__,
            "pydantic": pydantic.VERSION,
            "starlette": starlette.__version__,
        },
    }


# core.json is informational: it only feeds the coverage report, and A4 may
# regenerate it without changing the Python reference.
PROVENANCE_STRICT = ("a3_inventory_sha256", "controller_inventory_sha256",
                     "harness_sha256", "scenario_sha256")


# ─────────────────────────────────────────────────────────────────────────────
# Candidate comparison (allowed differences, README "Comparing a candidate")
# ─────────────────────────────────────────────────────────────────────────────

LEGACY_TO_CORE_TOPIC = {
    "node.online": "org.ozma.controller.core.node.registered",
    "node.offline": "org.ozma.controller.core.node.removed",
    "node.switched": "org.ozma.controller.core.focus.changed",
    "node.seat_config": "org.ozma.controller.core.node.updated",
    "user.created": "org.ozma.controller.core.user.created",
    "user.deleted": "org.ozma.controller.core.user.deleted",
    "seat.owner_changed": "org.ozma.controller.core.seat.owner_changed",
    "seat.shared": "org.ozma.controller.core.seat.shared",
    "seat.unshared": "org.ozma.controller.core.seat.unshared",
    "seat.destroying_warning": "org.ozma.controller.core.seat.destroying_warning",
}
# Core-only topics a candidate may add (contract.md "new" topics, plus
# re-registration and focus clearing which legacy did not publish).
CORE_EXTRA_TOPICS = {
    "org.ozma.controller.core.node.heartbeat",
    "org.ozma.controller.core.node.token_changed",
    "org.ozma.controller.core.node.registered",
    "org.ozma.controller.core.focus.changed",
    "org.ozma.controller.core.node.updated",
}


def check_topic_names() -> list[str]:
    """Topic names used above that core.json no longer publishes."""
    published = {t["topic"] for t in json.loads(CORE_JSON.read_text()).get("topics", [])}
    used = set(LEGACY_TO_CORE_TOPIC.values()) | CORE_EXTRA_TOPICS
    return sorted(used - published)


def _event_types(events: list[dict] | None) -> list[str] | None:
    if events is None:
        return None
    return [LEGACY_TO_CORE_TOPIC.get(e.get("type", ""), e.get("type", "")) for e in events]


def compare_records(base: dict[str, Any], cand: dict[str, Any]) -> list[dict[str, Any]]:
    """Return differences that are not allowed, plus known-defect notes."""
    diffs: list[dict[str, Any]] = []

    def add(step: Any, kind: str, detail: str, defect: str | None = None) -> None:
        diffs.append({"step": step, "kind": kind, "detail": detail,
                      "severity": "known-defect" if defect else "error",
                      **({"defect": defect} if defect else {})})

    bsteps, csteps = base.get("steps", []), cand.get("steps", [])
    if len(bsteps) != len(csteps):
        add(None, "steps", f"{len(bsteps)} baseline steps, {len(csteps)} candidate steps")
    for b, c in zip(bsteps, csteps):
        label = f"{b['index']} {b['name']}"
        defect = b.get("defect")
        br, cr = b.get("response", {}), c.get("response", {})
        if b["do"] == "http":
            if br.get("status") != cr.get("status"):
                add(label, "status", f"{br.get('status')} != {cr.get('status')}", defect)
                continue
            status = br.get("status", 0)
            if status == 422:
                pass  # A6: validation error bodies are framework-specific
            elif status >= 400:
                bcode = _extract(br, "body.detail.code")
                ccode = _extract(cr, "body.detail.code")
                if bcode != ccode:
                    add(label, "error-code", f"{bcode} != {ccode}", defect)
            elif br.get("body") != cr.get("body"):
                add(label, "body", "response bodies differ", defect)
        elif b["do"] == "ws":
            if br.get("accepted") != cr.get("accepted"):
                add(label, "ws", f"accepted {br.get('accepted')} != {cr.get('accepted')}", defect)
            elif br.get("accepted") and br.get("first_frame") != cr.get("first_frame"):
                add(label, "ws", "snapshot frame differs", defect)
        elif b["do"] == "internal" and br != cr:
            add(label, "internal", "internal op result differs", defect)
        bt, ct = _event_types(b.get("events")), _event_types(c.get("events"))
        if ct is None:
            add(label, "events", "candidate events not captured (warning)", "events-not-captured")
        elif bt is not None:
            filtered = [t for t in ct if t in bt or t not in CORE_EXTRA_TOPICS]
            if filtered != bt:
                add(label, "events", f"{bt} != {ct}", defect)
        bs, cs = b.get("state"), c.get("state")
        if cs is None:
            pass  # A3: candidate does not export Python-format state
        elif bs != cs:
            add(label, "state", "state files differ", defect)
    return diffs


# ─────────────────────────────────────────────────────────────────────────────
# CLI
# ─────────────────────────────────────────────────────────────────────────────

def _run_all(target: Any, scenarios: list[dict]) -> tuple[dict[str, str], list[dict]]:
    texts: dict[str, str] = {}
    hits: list[dict] = []
    for s in scenarios:
        record, h = run_scenario(target, s)
        texts[Path(s["_file"]).stem] = dump(record)
        hits.extend(h)
    return texts, hits


def _print_coverage(report: dict[str, Any]) -> None:
    print("Core routes in scope (nodes, tokens, focus, users/auth, status):")
    for e in report["in_scope"]:
        mark = "ok " if e["exercised"] else "-- "
        methods = ", ".join(f"{m} {e['methods'][m]}" for m in sorted(e["methods"]))
        print(f"  {mark}{e['category']:<11} {e['path']}  [{methods}]")
    missing = [e for e in report["in_scope"] if not e["exercised"]]
    print(f"in scope: {len(report['in_scope'])}, exercised: "
          f"{len(report['in_scope']) - len(missing)}, not exercised: {len(missing)}")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("scenarios", nargs="*", help="scenario names (default: all)")
    mode = ap.add_mutually_exclusive_group()
    mode.add_argument("--record", action="store_true", help="write baselines and provenance")
    mode.add_argument("--check", action="store_true", help="re-run and fail on any difference")
    ap.add_argument("--repeat", type=int, default=1, help="run N times and require identical output")
    ap.add_argument("--coverage", action="store_true", help="print core route coverage")
    ap.add_argument("--target-config", type=Path, help="HTTP target config (candidate)")
    ap.add_argument("--out", type=Path, help="write records to this directory")
    args = ap.parse_args(argv)

    scenarios = load_scenarios(args.scenarios or None)
    target: Any = HttpTarget(json.loads(args.target_config.read_text())) \
        if args.target_config else PythonTarget()

    if args.check:
        if args.target_config:
            raise SystemExit("--check replays the Python reference; use --out to compare a candidate")
        if not PROVENANCE.exists():
            raise SystemExit("no baseline: run --record first")
        recorded = json.loads(PROVENANCE.read_text())
        current = provenance(scenarios if not args.scenarios else load_scenarios())
        failures = [k for k in PROVENANCE_STRICT if recorded.get(k) != current.get(k)]
        for k in failures:
            print(f"PROVENANCE CHANGED: {k}\n  recorded: {recorded.get(k)}\n  current:  {current.get(k)}")

    runs = []
    hits: list[dict] = []
    for _ in range(max(1, args.repeat)):
        texts, hits = _run_all(target, scenarios)
        runs.append(texts)
    repeat_ok = all(r == runs[0] for r in runs[1:])
    if not repeat_ok:
        for name in runs[0]:
            for i, r in enumerate(runs[1:], 2):
                if r[name] != runs[0][name]:
                    print(f"NONDETERMINISTIC: {name} differs between run 1 and run {i}")
                    sys.stdout.writelines(list(difflib.unified_diff(
                        runs[0][name].splitlines(True), r[name].splitlines(True),
                        "run1", f"run{i}", n=2))[:60])
    texts = runs[0]
    rc = 0 if repeat_ok else 1

    if args.out:
        args.out.mkdir(parents=True, exist_ok=True)
        for name, text in texts.items():
            (args.out / f"{name}.json").write_text(text)
        print(f"wrote {len(texts)} record(s) to {args.out}")
        if args.target_config:
            all_diffs: dict[str, list] = {}
            for name, text in texts.items():
                bpath = BASELINE_DIR / f"{name}.json"
                if not bpath.exists():
                    all_diffs[name] = [{"kind": "baseline", "detail": "missing", "severity": "error"}]
                    continue
                all_diffs[name] = compare_records(json.loads(bpath.read_text()), json.loads(text))
            stale = check_topic_names()
            if stale:
                all_diffs["_harness"] = [{"kind": "topics", "severity": "error",
                                          "detail": f"topic names not in core.json: {stale}"}]
            (args.out / "comparison.json").write_text(dump(all_diffs))
            errors = sum(1 for d in all_diffs.values() for x in d if x["severity"] == "error")
            known = sum(1 for d in all_diffs.values() for x in d if x["severity"] != "error")
            print(f"comparison: {errors} disallowed difference(s), {known} known-defect/warning "
                  f"difference(s); see {args.out / 'comparison.json'}")
            rc = rc or (1 if errors else 0)

    if args.record:
        if not repeat_ok:
            print("not recording: output is not deterministic")
            return 1
        BASELINE_DIR.mkdir(parents=True, exist_ok=True)
        for name, text in texts.items():
            (BASELINE_DIR / f"{name}.json").write_text(text)
        prov = provenance(load_scenarios())
        prov["coverage"] = coverage(hits) if not args.scenarios else None
        PROVENANCE.write_text(dump(prov))
        print(f"recorded {len(texts)} baseline(s) in {BASELINE_DIR.relative_to(REPO)}")

    if args.check:
        mismatched = []
        for name, text in texts.items():
            bpath = BASELINE_DIR / f"{name}.json"
            base = bpath.read_text() if bpath.exists() else ""
            if base != text:
                mismatched.append(name)
                print(f"BASELINE DIFFERS: {name}")
                sys.stdout.writelines(list(difflib.unified_diff(
                    base.splitlines(True), text.splitlines(True),
                    f"baseline/{name}.json", "replay", n=2))[:80])
        ok = not mismatched and not failures and repeat_ok
        print(f"check: {len(texts)} scenario(s), {len(mismatched)} differ, "
              f"provenance {'ok' if not failures else 'CHANGED'}, "
              f"repeat {'ok' if repeat_ok else 'NONDETERMINISTIC'} -> {'PASS' if ok else 'FAIL'}")
        rc = 0 if ok else 1

    if args.coverage:
        _print_coverage(coverage(hits))

    if not (args.record or args.check or args.out or args.coverage):
        print(f"ran {len(texts)} scenario(s) x{max(1, args.repeat)}: "
              f"{'deterministic' if repeat_ok else 'NONDETERMINISTIC'}")
        failed = [(n, s["index"]) for n, t in texts.items()
                  for s in json.loads(t)["steps"] if s.get("expect_ok") is False]
        for n, i in failed:
            print(f"expectation failed: {n} step {i}")
    return rc


if __name__ == "__main__":
    raise SystemExit(main())
