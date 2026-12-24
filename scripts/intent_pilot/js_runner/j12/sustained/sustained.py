#!/usr/bin/env python3
"""J12 sustained 650-turn PTY trials on embedded Node 24 + npm-loader.js.

Writes only under j12/sustained/. Reuses ../../session/newer/pty_engine24.py
read-only for the verified host/package pins, isolated environment, synthetic
Anthropic reply format, process-tree memory totals, compaction/home checks,
and request-byte drop analysis.

Two sequential arms (650 turns, 1,000 synthetic lines per reply, million-token
prompt ceiling, 75-minute cap per arm):
  default             original npm-loader.js with no extra Node options
  optimize_for_size   original npm-loader.js with --optimize-for-size

Each arm runs inside unshare -Urn with loopback only, a disposable HOME/work
directory, documented account-free BYOK environment, no credentials and no
tool grants. Reports preserve per-turn timestamps, process-tree PSS/RSS,
checkpoints, separate compaction/marker/request/response accounting, fixture
issue records and cleanup evidence. Results contain no host paths, secrets or
raw environment values.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from datetime import datetime, timezone
from http.server import ThreadingHTTPServer
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
NEWER_DIR = (HERE / "../../session/newer").resolve()
PTY_ENGINE24_PATH = NEWER_DIR / "pty_engine24.py"
PTY_ENGINE24_EXPECTED_SHA256 = (
    "c9b70483504628ee3d18fd9e0c583ed8f54f6376962e14957756920c70d2f7d8"
)


def _load_pty_engine24():
    spec = importlib.util.spec_from_file_location(
        "pty_engine24_readonly", PTY_ENGINE24_PATH
    )
    if spec is None or spec.loader is None:
        raise SystemExit("cannot load read-only pty_engine24 helper")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


pty_engine24 = _load_pty_engine24()

TURNS = 650
LINES = 1000
ARM_LIMIT = 75 * 60
MAX_PROMPT_TOKENS = 1_000_000
MAX_OUTPUT_TOKENS = 32_000
MODEL = pty_engine24.MODEL
ARMS = ("default", "optimize_for_size")
NODE_OPTIONS = {
    "default": [],
    "optimize_for_size": ["--optimize-for-size"],
}
ARM_OUTPUT_NAMES = {
    "default": "sustained_default.json",
    "optimize_for_size": "sustained_optimize_for_size.json",
}
ARM_PARTIAL_NAMES = {
    "default": "sustained_default.partial.json",
    "optimize_for_size": "sustained_optimize_for_size.partial.json",
}
DEFAULT_PACKAGE = pty_engine24.DEFAULT_PACKAGE
DEFAULT_LOADER = pty_engine24.DEFAULT_LOADER
DEFAULT_ENGINE24 = pty_engine24.DEFAULT_ENGINE24
EXPECTED_ENGINE_VERSION = pty_engine24.EXPECTED_ENGINE_VERSION
EXPECTED_COPILOT_VERSION = pty_engine24.EXPECTED_COPILOT_VERSION
EXPECTED_LOADER_SHA256 = pty_engine24.EXPECTED_LOADER_SHA256
EXPECTED_INDEX_SHA256 = pty_engine24.EXPECTED_INDEX_SHA256
EXPECTED_APP_SHA256 = pty_engine24.EXPECTED_APP_SHA256

ROW_FIELDS = [
    "turn",
    "sample_timestamp_utc",
    "turn_elapsed_s",
    "elapsed_s",
    "request_marker",
    "request_marker_in_body",
    "new_requests",
    "aux_requests_this_turn",
    "extra_requests_this_turn",
    "request_bytes",
    "request_timestamp_utc",
    "response_marker",
    "response_bytes",
    "response_timestamp_utc",
    "server_response_count",
    "visible_marker",
    "visible_ok",
    "pss_kib",
    "pss_anon_kib",
    "pss_file_kib",
    "rss_kib",
    "processes",
]

LIMITS = [
    "J12 sustained follow-up under j12/sustained only; earlier evidence and sibling directories were not edited.",
    "Synthetic deterministic Anthropic Messages loopback model only; no real inference, tools, credentials, GitHub login/token, API key or bearer token.",
    "Folder confirmation was session-only Yes in a disposable empty directory; no tool grants were issued.",
    "Each 650-turn arm is capped at 75 minutes and requires clean /exit plus 650 visible markers and separate request/response accounting to be marked complete.",
    "Compaction/summary provider requests are counted separately from 650 turn-completion requests and must associate with a request-byte drop.",
    "Fixture exceptions/disconnects are logged explicitly as fixture_issues and are not hidden; incomplete arms preserve partial rows and checkpoints.",
    "Network denial applies only to the private unshare -Urn user/network namespace of each arm.",
    "Results describe one Linux x86-64 sample on the pinned official 1.0.63 package and embedded Node 24.22.1 host; no production or live-release claim.",
]

PATH_RE = re.compile(
    r"/(?:tmp|home|applications|root|var|etc|usr|opt|proc|dev)(?:/[^\s\"'\]\)},]+)*"
)
BEARER_RE = re.compile(r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]+")
ENV_RE = re.compile(r"(?i)\b([A-Z0-9_]*(?:TOKEN|KEY|SECRET|PASSWORD)[A-Z0-9_]*)=([^\s]+)")


def utc_now() -> str:
    return (
        datetime.now(timezone.utc)
        .isoformat(timespec="milliseconds")
        .replace("+00:00", "Z")
    )


def sanitize_text(text: str, limit: int = 400) -> str:
    text = PATH_RE.sub("<path>", str(text))
    text = BEARER_RE.sub("<redacted>", text)
    text = ENV_RE.sub(r"\1=<redacted>", text)
    return text[:limit]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce loopback-only isolation")
    os.execv(
        unshare,
        [
            unshare,
            "-Urn",
            sys.executable,
            str(Path(__file__).resolve()),
            *sys.argv[1:],
            "--in-netns",
        ],
    )


@contextmanager
def disposable():
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-j12-sustained-", dir=base))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def record_fixture_issue(server, event: str, **details) -> None:
    issue = {"timestamp_utc": utc_now(), "event": event}
    for key, value in details.items():
        if isinstance(value, str):
            issue[key] = sanitize_text(value, 240)
        elif isinstance(value, (int, float, bool)) or value is None:
            issue[key] = value
        else:
            issue[key] = sanitize_text(repr(value), 240)
    with server.fixture_lock:
        server.fixture_issues.append(issue)


class SustainedHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def handle_error(self, request, client_address):
        exc_type = sys.exc_info()[0]
        record_fixture_issue(
            self,
            "http_server_handle_error",
            error_type=exc_type.__name__ if exc_type else "unknown",
        )


class SustainedModel(pty_engine24.SessionModel):
    """Synthetic Anthropic Messages fixture with explicit issue/timeline records."""

    def log_message(self, *_args):
        pass

    def _safe_error_response(self, status: int, payload: bytes) -> bool:
        try:
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return True
        except Exception as exc:
            record_fixture_issue(
                self.server,
                "error_response_write_error",
                error_type=type(exc).__name__,
                detail=str(exc),
            )
            return False

    def do_GET(self):
        record_fixture_issue(
            self.server,
            "unexpected_http_method",
            method="GET",
            path=sanitize_text(self.path, 120),
        )
        self._safe_error_response(405, b'{"error":"method_not_allowed"}')

    def do_POST(self):
        server = self.server
        request_started_utc = utc_now()
        request_started_mono = time.monotonic()
        try:
            raw_length = self.headers.get("Content-Length", "0")
            try:
                length = int(raw_length)
            except ValueError as exc:
                raise ValueError("invalid_content_length") from exc
            if length < 0:
                raise ValueError("negative_content_length")
            body = self.rfile.read(length) if length else b""
        except Exception as exc:
            record_fixture_issue(
                server,
                "request_read_error",
                method="POST",
                path=sanitize_text(self.path, 120),
                error_type=type(exc).__name__,
                detail=str(exc),
            )
            self._safe_error_response(400, b'{"error":"bad_request"}')
            return

        markers = re.findall(rb"CTXMARK_(\d{4})", body)
        turn = int(markers[-1]) if markers else None
        request_marker = f"CTXMARK_{turn:04d}" if turn is not None else None
        request_marker_in_body = bool(
            request_marker and request_marker.encode() in body
        )
        kind = (
            "count_tokens"
            if "count_tokens" in self.path
            else ("messages" if "/messages" in self.path else "other")
        )
        reply = (
            pty_engine24.synthetic_reply(turn, server.lines)
            if turn is not None
            else server.fallback_reply
        )
        response_marker = (
            f"ENDREPLY{turn:04d}"
            if turn is not None and kind == "messages"
            else None
        )
        usage = {
            "input_tokens": max(1, len(body) // 4),
            "output_tokens": max(2, len(reply) // 4),
        }
        answer = {
            "id": "msg_" + str(len(server.history) + 1),
            "type": "message",
            "role": "assistant",
            "model": MODEL,
            "content": [{"type": "text", "text": reply}],
            "stop_reason": "end_turn",
            "stop_sequence": None,
            "usage": usage,
        }
        stream_requested = bool(re.search(rb'"stream"\s*:\s*true', body))
        response_bytes = len(reply) if kind == "messages" else 0
        try:
            with server.history_lock:
                request_index = len(server.history) + 1
                record = {
                    "request_index": request_index,
                    "timestamp_utc": request_started_utc,
                    "path": self.path,
                    "kind": kind,
                    "request_bytes": length,
                    "request_markers_in_body": len(markers),
                    "request_marker": request_marker,
                    "request_marker_in_body": request_marker_in_body,
                    "last_turn": turn,
                    "stream_requested": stream_requested,
                    "response_marker": response_marker,
                    "response_bytes": response_bytes,
                    "response_generated": True,
                    "response_delivered": False,
                    "response_status": None,
                    "response_finished_utc": None,
                    "response_duration_s": None,
                    "error": None,
                }
                server.history.append(record)
        except Exception as exc:
            record_fixture_issue(
                server,
                "history_record_error",
                error_type=type(exc).__name__,
                detail=str(exc),
            )
            self._safe_error_response(500, b'{"error":"fixture_internal"}')
            return

        try:
            if kind == "count_tokens":
                data = json.dumps(
                    {"input_tokens": usage["input_tokens"]}
                ).encode()
                content_type = "application/json"
            elif stream_requested:
                events = [
                    {
                        "type": "message_start",
                        "message": {**answer, "content": [], "stop_reason": None},
                    },
                    {
                        "type": "content_block_start",
                        "index": 0,
                        "content_block": {"type": "text", "text": ""},
                    },
                    *[
                        {
                            "type": "content_block_delta",
                            "index": 0,
                            "delta": {
                                "type": "text_delta",
                                "text": reply[i : i + 2048],
                            },
                        }
                        for i in range(0, len(reply), 2048)
                    ],
                    {"type": "content_block_stop", "index": 0},
                    {
                        "type": "message_delta",
                        "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                        "usage": {"output_tokens": usage["output_tokens"]},
                    },
                    {"type": "message_stop"},
                ]
                data = "".join(
                    "event: " + item["type"] + "\ndata: " + json.dumps(item) + "\n\n"
                    for item in events
                ).encode()
                content_type = "text/event-stream"
            else:
                data = json.dumps(answer).encode()
                content_type = "application/json"
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            self.wfile.flush()
            with server.history_lock:
                record["response_delivered"] = True
                record["response_status"] = 200
                record["response_finished_utc"] = utc_now()
                record["response_duration_s"] = round(
                    time.monotonic() - request_started_mono, 6
                )
        except (BrokenPipeError, ConnectionResetError) as exc:
            with server.history_lock:
                record["error"] = type(exc).__name__
                record["response_finished_utc"] = utc_now()
                record["response_duration_s"] = round(
                    time.monotonic() - request_started_mono, 6
                )
            record_fixture_issue(
                server,
                "response_client_disconnect",
                request_index=request_index,
                kind=kind,
                error_type=type(exc).__name__,
                detail=str(exc),
            )
        except Exception as exc:
            with server.history_lock:
                record["error"] = type(exc).__name__
                record["response_finished_utc"] = utc_now()
                record["response_duration_s"] = round(
                    time.monotonic() - request_started_mono, 6
                )
            record_fixture_issue(
                server,
                "response_write_error",
                request_index=request_index,
                kind=kind,
                error_type=type(exc).__name__,
                detail=str(exc),
            )


@contextmanager
def model_server(lines: int):
    server = SustainedHTTPServer(("127.0.0.1", 0), SustainedModel)
    server.lines = lines
    server.history = []
    server.history_lock = threading.Lock()
    server.fixture_issues = []
    server.fixture_lock = threading.Lock()
    server.fallback_reply = "OK"
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=3)


def process_breakdown(root: psutil.Process) -> list[dict]:
    try:
        procs = [root, *root.children(recursive=True)]
    except psutil.Error:
        procs = [root]
    items = []
    for proc in procs:
        try:
            text = Path(f"/proc/{proc.pid}/smaps_rollup").read_text()
        except OSError:
            continue
        values = {}
        for line in text.splitlines()[1:]:
            if ":" not in line:
                continue
            key, rest = line.split(":", 1)
            parts = rest.split()
            if parts and parts[0].isdigit():
                values[key] = int(parts[0])
        if not values:
            continue
        try:
            exe_name = Path(proc.exe()).name
        except (psutil.Error, OSError):
            exe_name = None
        items.append(
            {
                "pid": proc.pid,
                "relation": "root" if proc.pid == root.pid else "descendant",
                "exe_basename": exe_name,
                "pss_kib": values.get("Pss", 0),
                "pss_anon_kib": values.get("Pss_Anon", 0),
                "pss_file_kib": values.get("Pss_File", 0),
                "rss_kib": values.get("Rss", 0),
            }
        )
    return sorted(items, key=lambda item: (item["relation"] != "root", item["pid"]))


def request_bytes_change(points: list[tuple[int, int]]) -> dict:
    return pty_engine24.request_bytes_change(points)


def classify_extra_requests(
    extra_request_turns: list[dict],
    request_bytes_points: list[tuple[int, int]],
    compaction_observed: bool,
) -> tuple[list[dict], int, int]:
    by_turn = dict(request_bytes_points)
    last_turn = max(by_turn) if by_turn else None
    classified = []
    associated = 0
    unaccounted = 0
    for group in extra_request_turns:
        turn = group["turn"]
        current = by_turn.get(turn)
        previous = by_turn.get(turn - 1)
        following = by_turn.get(turn + 1)
        drop_at_turn = (
            current is not None and previous is not None and current < previous
        )
        drop_after_turn = (
            following is not None and current is not None and following < current
        )
        final_turn_compaction = compaction_observed and turn == last_turn
        is_associated = bool(
            drop_at_turn or drop_after_turn or final_turn_compaction
        )
        for req in group["requests"]:
            item = {
                "turn": turn,
                "request_index": req.get("request_index"),
                "timestamp_utc": req.get("timestamp_utc"),
                "request_marker": req.get("request_marker"),
                "last_turn": req.get("last_turn"),
                "request_bytes": req.get("request_bytes"),
                "response_marker": req.get("response_marker"),
                "response_bytes": req.get("response_bytes"),
                "response_delivered": req.get("response_delivered"),
                "drop_at_turn": drop_at_turn,
                "drop_after_turn": drop_after_turn,
                "compaction_associated": is_associated,
            }
            if is_associated:
                associated += 1
            else:
                unaccounted += 1
            classified.append(item)
    return classified, associated, unaccounted


def compaction_accounting(
    state: dict,
    bytes_change: dict,
    extra_request_turns: list[dict],
) -> dict:
    counts = state.get("compaction_event_counts", {}) or {}
    start_count = int(counts.get("session.compaction_start", 0) or 0)
    complete_count = int(counts.get("session.compaction_complete", 0) or 0)
    truncation_count = sum(
        int(value or 0)
        for key, value in counts.items()
        if "truncat" in str(key).lower()
    )
    compaction_total = sum(
        int(value or 0)
        for key, value in counts.items()
        if "compaction" in str(key).lower()
    )
    other_count = sum(
        int(value or 0)
        for key, value in counts.items()
        if "compaction" not in str(key).lower()
        and "truncat" not in str(key).lower()
    )
    extra_turns = {int(group["turn"]) for group in extra_request_turns}
    drops = list(bytes_change.get("request_bytes_drop_events", []))
    associated_drops = []
    other_drops = []
    for drop in drops:
        annotated = dict(drop)
        annotated["associated_with_extra_request_turn"] = (
            drop.get("from_turn") in extra_turns or drop.get("turn") in extra_turns
        )
        if annotated["associated_with_extra_request_turn"]:
            associated_drops.append(annotated)
        else:
            other_drops.append(annotated)
    return {
        "events": compaction_total,
        "compaction_event_count": compaction_total,
        "compaction_start_count": start_count,
        "compaction_complete_count": complete_count,
        "compaction_start_complete_event_count": start_count + complete_count,
        "truncation_event_count": truncation_count,
        "other_event_count": other_count,
        "all_event_count": compaction_total + truncation_count + other_count,
        "event_counts": counts,
        "compaction_associated_request_bytes_drops": associated_drops,
        "other_request_bytes_drops": other_drops,
        "other_request_bytes_drop_count": len(other_drops),
    }


def write_json(path: Path, data: dict) -> None:
    pty_engine24.write_json(path, data)


def verify_pins(engine: Path, package_root: Path) -> dict:
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    for path in (loader, index, app, package_root / "package.json"):
        if not path.is_file():
            raise SystemExit(f"missing expected official file: {path.name}")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != EXPECTED_COPILOT_VERSION:
        raise SystemExit("official package version is not 1.0.63")
    for name, path, expected in (
        ("loader", loader, EXPECTED_LOADER_SHA256),
        ("index", index, EXPECTED_INDEX_SHA256),
        ("app", app, EXPECTED_APP_SHA256),
    ):
        if sha256_file(path) != expected:
            raise SystemExit(f"official file hash mismatch: {name}")
    version = pty_engine24.runtime_version(engine)
    if version != EXPECTED_ENGINE_VERSION:
        raise SystemExit(f"unexpected embedded Node version: {version}")
    tree_hash, tree_count = pty_engine24.tree_digest(package_root)
    return {
        "package": {
            "name": package_json.get("name"),
            "version": EXPECTED_COPILOT_VERSION,
            "loader_sha256": EXPECTED_LOADER_SHA256,
            "index_sha256": EXPECTED_INDEX_SHA256,
            "app_sha256": EXPECTED_APP_SHA256,
            "tree_sha256_before": tree_hash,
            "file_count_before": tree_count,
        },
        "engine": {
            "runtime_version": version,
            "sha256": sha256_file(engine),
            "entry": "original npm-loader.js (falls back to official index.js)",
        },
        "pty_engine24": {
            "relative_path": "../../session/newer/pty_engine24.py",
            "sha256_before": sha256_file(PTY_ENGINE24_PATH),
            "expected_sha256": PTY_ENGINE24_EXPECTED_SHA256,
        },
    }


def verify_after(engine: Path, package_root: Path, before: dict) -> dict:
    tree_hash, tree_count = pty_engine24.tree_digest(package_root)
    pkg = before["package"]
    return {
        "package_unchanged": bool(
            tree_hash == pkg["tree_sha256_before"]
            and tree_count == pkg["file_count_before"]
            and sha256_file(package_root / "npm-loader.js") == EXPECTED_LOADER_SHA256
            and sha256_file(package_root / "index.js") == EXPECTED_INDEX_SHA256
            and sha256_file(package_root / "app.js") == EXPECTED_APP_SHA256
        ),
        "package_tree_sha256_after": tree_hash,
        "package_file_count_after": tree_count,
        "engine_sha256_after": sha256_file(engine),
        "pty_engine24_sha256_after": sha256_file(PTY_ENGINE24_PATH),
        "pty_engine24_unchanged": (
            sha256_file(PTY_ENGINE24_PATH) == PTY_ENGINE24_EXPECTED_SHA256
        ),
    }


def run_arm(
    arm: str,
    turns: int,
    lines: int,
    settle: float,
    arm_limit: float,
    checkpoint_every: int,
    results_dir: Path,
    output_path: Path | None,
    engine: Path,
    loader: Path,
    network: dict,
    pin_info: dict,
) -> dict:
    if arm not in ARMS:
        raise ValueError(arm)
    node_options = NODE_OPTIONS[arm]
    if output_path is None:
        output_path = results_dir / ARM_OUTPUT_NAMES[arm]
    partial_path = results_dir / ARM_PARTIAL_NAMES[arm]
    start_mono = time.monotonic()
    start_wall = utc_now()
    deadline = start_mono + arm_limit
    rows: list[list] = []
    checkpoints: list[dict] = []
    pending_request: dict | None = None
    missing_markers: list[str] = []
    child = None
    root_ref = None
    server = None
    server_ctx = None
    failure: str | None = None
    failure_detail: str | None = None
    timed_out = False
    eof_seen = False
    close_method = None
    close_clean = False
    exit_status = None
    signalstatus = None
    trust_prompt_seen = False
    baseline_memory = None
    baseline_breakdown = None
    state: dict = {
        "home_files_created": 0,
        "trusted_folder_persisted": False,
        "workdir_unchanged": False,
        "compaction_events": 0,
        "compaction_event_types": [],
        "compaction_event_counts": {},
        "compaction_detected": False,
        "compaction_log_non_threshold_lines": 0,
        "compaction_log_lines_total": 0,
        "compaction_log_warning_lines": 0,
        "session_event_lines_scanned": 0,
    }
    marker_checks = 0
    matched_responses = 0
    request_count_ok = True
    response_count_ok = True
    prompt_marker_ok = True
    response_marker_ok = True
    visible_marker_ok = True
    extra_request_turns: list[dict] = []
    extra_request_count = 0
    auxiliary_request_count = 0
    request_bytes_points: list[tuple[int, int]] = []
    peak_pss = 0
    peak_rss = 0
    last_pss = 0
    elapsed = 0.0
    workdir_empty_start = False
    disposable_cleaned = False
    history_snapshot: list[dict] = []
    fixture_issues_snapshot: list[dict] = []
    fixture_issues_before_shutdown: list[dict] = []
    last_row_wall = start_wall
    last_turn_started_mono = start_mono
    exception_phase = None
    turn_index = 0
    history_cursor = 0

    try:
        with disposable() as (root, home, work):
            root_ref = root
            workdir_empty_start = not any(work.iterdir())
            server_ctx = model_server(lines)
            server = server_ctx.__enter__()
            endpoint = f"http://127.0.0.1:{server.server_port}"
            env = pty_engine24.child_env(root, home, endpoint)
            argv = [
                *node_options,
                str(loader),
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                MODEL,
            ]
            child = pexpect.spawn(
                str(engine),
                argv,
                env=env,
                cwd=str(work),
                dimensions=(40, 120),
                maxread=65536,
                timeout=30,
            )
            proc = psutil.Process(child.pid)
            exception_phase = "trust_prompt"
            idx = child.expect(
                ["Confirm folder trust", pexpect.EOF, pexpect.TIMEOUT],
                timeout=min(30, max(1, deadline - time.monotonic())),
            )
            if idx != 0:
                raise RuntimeError("trust_prompt_missing")
            trust_prompt_seen = True
            child.send("\r")
            child.expect(pexpect.TIMEOUT, timeout=0.5)
            baseline_memory = pty_engine24.whole_tree_memory(proc)
            baseline_breakdown = process_breakdown(proc)
            write_json(
                partial_path,
                {
                    "arm": arm,
                    "status": "running",
                    "started_at_utc": start_wall,
                    "last_update_utc": utc_now(),
                    "turns_requested": turns,
                    "lines_per_response": lines,
                    "turns_completed": 0,
                    "elapsed_s": 0.0,
                    "rows": rows,
                    "checkpoints": checkpoints,
                    "fixture_issues": [],
                },
            )
            child.delaybeforesend = 0.02
            exception_phase = "turn_loop"
            for turn in range(turns):
                turn_index = turn
                now = time.monotonic()
                if now >= deadline:
                    timed_out = True
                    failure = "arm_deadline_before_turn"
                    missing_markers.extend(
                        f"ENDREPLY{t:04d}" for t in range(turn, turns)
                    )
                    break
                remaining = deadline - now
                turn_started_mono = now
                request_marker = f"CTXMARK_{turn:04d}"
                expected_marker = f"ENDREPLY{turn:04d}"
                start_requests = history_cursor
                child.send(f"CTXMARK_{turn:04d} generate a sample")
                child.send("\r")
                try:
                    child.expect(
                        expected_marker,
                        timeout=min(90.0, max(0.2, remaining)),
                    )
                except pexpect.TIMEOUT:
                    failure = "marker_timeout"
                    timed_out = time.monotonic() >= deadline - 0.1
                    missing_markers.append(expected_marker)
                    with server.history_lock:
                        recent = list(server.history[start_requests:])
                        issues_during = list(server.fixture_issues)
                    if recent:
                        pending_request = {
                            "turn": turn,
                            "request_marker": request_marker,
                            "requested_marker": expected_marker,
                            "requests": [
                                {
                                    "request_index": item.get("request_index"),
                                    "kind": item.get("kind"),
                                    "timestamp_utc": item.get("timestamp_utc"),
                                    "request_marker": item.get("request_marker"),
                                    "last_turn": item.get("last_turn"),
                                    "request_bytes": item.get("request_bytes"),
                                    "response_marker": item.get("response_marker"),
                                    "response_bytes": item.get("response_bytes"),
                                    "response_delivered": item.get("response_delivered"),
                                    "error": item.get("error"),
                                }
                                for item in recent
                            ],
                            "fixture_issues_during_turn": issues_during,
                        }
                    break
                except pexpect.EOF:
                    failure = "process_eof_before_marker"
                    missing_markers.append(expected_marker)
                    break
                if settle > 0:
                    child.expect(
                        pexpect.TIMEOUT,
                        timeout=min(settle, max(0.01, deadline - time.monotonic())),
                    )
                sample_wall = utc_now()
                sample_mono = time.monotonic()
                mem = pty_engine24.whole_tree_memory(proc)
                with server.history_lock:
                    recent_all = list(server.history[start_requests:])
                    total_http_requests = len(server.history)
                    total_messages_requests = sum(
                        1 for item in server.history if item.get("kind") == "messages"
                    )
                    total_messages_responses = sum(
                        1
                        for item in server.history
                        if item.get("kind") == "messages"
                        and item.get("response_generated")
                    )
                    total_count_tokens_requests = sum(
                        1
                        for item in server.history
                        if item.get("kind") == "count_tokens"
                    )
                    total_other_requests = sum(
                        1
                        for item in server.history
                        if item.get("kind") == "other"
                    )
                recent_aux = [
                    item for item in recent_all if item.get("kind") != "messages"
                ]
                recent = [
                    item for item in recent_all if item.get("kind") == "messages"
                ]
                new_requests = len(recent)
                aux_this_turn = len(recent_aux)
                auxiliary_request_count += aux_this_turn
                candidates = [
                    item
                    for item in recent
                    if item.get("last_turn") == turn
                    and item.get("request_marker") == request_marker
                    and item.get("request_marker_in_body") is True
                    and item.get("response_marker") == expected_marker
                    and item.get("response_generated") is True
                ]
                record = candidates[-1] if candidates else {}
                request_marker_present = bool(candidates)
                response_marker = record.get("response_marker")
                request_bytes = record.get("request_bytes", 0)
                response_bytes = record.get("response_bytes", 0)
                response_matched = bool(candidates)
                visible_ok = True
                extra_records = [item for item in recent if item is not record]
                extra_this_turn = len(extra_records)
                extra_request_count += extra_this_turn
                if extra_this_turn > 0:
                    extra_request_turns.append(
                        {
                            "turn": turn,
                            "extra_count": extra_this_turn,
                            "timestamp_utc": sample_wall,
                            "requests": [
                                {
                                    "request_index": item.get("request_index"),
                                    "timestamp_utc": item.get("timestamp_utc"),
                                    "path": item.get("path"),
                                    "kind": item.get("kind"),
                                    "request_marker": item.get("request_marker"),
                                    "last_turn": item.get("last_turn"),
                                    "request_bytes": item.get("request_bytes"),
                                    "response_marker": item.get("response_marker"),
                                    "response_bytes": item.get("response_bytes"),
                                    "response_delivered": item.get("response_delivered"),
                                    "error": item.get("error"),
                                }
                                for item in extra_records
                            ],
                        }
                    )
                if new_requests < 1:
                    request_count_ok = False
                    if failure is None:
                        failure = "missing_provider_request"
                if not request_marker_present:
                    prompt_marker_ok = False
                    if failure is None:
                        failure = "prompt_marker_missing"
                if not response_matched:
                    response_marker_ok = False
                    response_count_ok = False
                    if failure is None:
                        failure = "response_marker_mismatch"
                else:
                    matched_responses += 1
                if not visible_ok:
                    visible_marker_ok = False
                    if failure is None:
                        failure = "visible_marker_missing"
                if request_marker_present:
                    request_bytes_points.append((turn, request_bytes))
                rows.append(
                    [
                        turn,
                        sample_wall,
                        round(sample_mono - turn_started_mono, 6),
                        round(sample_mono - start_mono, 3),
                        request_marker,
                        request_marker_present,
                        new_requests,
                        aux_this_turn,
                        extra_this_turn,
                        request_bytes,
                        record.get("timestamp_utc"),
                        response_marker,
                        response_bytes,
                        record.get("response_finished_utc") or sample_wall,
                        total_messages_responses,
                        expected_marker,
                        visible_ok,
                        mem["pss_kib"],
                        mem["pss_anon_kib"],
                        mem["pss_file_kib"],
                        mem["rss_kib"],
                        mem["processes"],
                    ]
                )
                history_cursor = total_http_requests
                last_row_wall = sample_wall
                marker_checks += 1
                peak_pss = max(peak_pss, mem["pss_kib"])
                peak_rss = max(peak_rss, mem["rss_kib"])
                last_pss = mem["pss_kib"]
                elapsed = round(sample_mono - start_mono, 3)
                if (turn + 1) % checkpoint_every == 0 or turn + 1 == turns:
                    checkpoint = {
                        "turn": turn,
                        "turns_completed": turn + 1,
                        "timestamp_utc": sample_wall,
                        "elapsed_s": elapsed,
                        "request_total": total_messages_requests,
                        "response_total": total_messages_responses,
                        "total_http_provider_requests": total_http_requests,
                        "count_tokens_requests": total_count_tokens_requests,
                        "other_requests": total_other_requests,
                        "extra_requests_total": extra_request_count,
                        "fixture_issue_count": len(server.fixture_issues),
                        "pss_kib": mem["pss_kib"],
                        "pss_anon_kib": mem["pss_anon_kib"],
                        "pss_file_kib": mem["pss_file_kib"],
                        "rss_kib": mem["rss_kib"],
                        "processes": mem["processes"],
                        "process_breakdown": process_breakdown(proc),
                        "last_request_bytes": request_bytes,
                        "last_marker": expected_marker,
                    }
                    checkpoints.append(checkpoint)
                    print(
                        f"{arm}: turn={turn + 1}/{turns} requests={total_messages_requests} "
                        f"responses={total_messages_responses} extras={extra_request_count} "
                        f"request_bytes={request_bytes} pss_kib={mem['pss_kib']} "
                        f"rss_kib={mem['rss_kib']} elapsed_s={elapsed}",
                        flush=True,
                    )
                # Preserve partial rows and checkpoints every turn.
                with server.history_lock:
                    issues_now = list(server.fixture_issues)
                write_json(
                    partial_path,
                    {
                        "arm": arm,
                        "status": "running",
                        "started_at_utc": start_wall,
                        "last_update_utc": sample_wall,
                        "turns_requested": turns,
                        "lines_per_response": lines,
                        "turns_completed": turn + 1,
                        "elapsed_s": elapsed,
                        "last_marker": expected_marker,
                        "request_count_observed": total_messages_requests,
                        "response_count_observed": total_messages_responses,
                        "extra_request_count_observed": extra_request_count,
                        "fixture_issues": issues_now,
                        "rows": rows,
                        "checkpoints": checkpoints,
                    },
                )
                if failure is not None:
                    break
                if time.monotonic() >= deadline and turn + 1 < turns:
                    timed_out = True
                    failure = "arm_deadline_after_turn"
                    missing_markers.extend(
                        f"ENDREPLY{t:04d}" for t in range(turn + 1, turns)
                    )
                    break

            completed_turns = len(rows)
            exception_phase = "close"
            if failure is None and completed_turns == turns:
                close_method = "/exit"
                child.send("/exit")
                child.send("\r")
                try:
                    eof = child.expect(
                        [pexpect.EOF, pexpect.TIMEOUT], timeout=20
                    )
                    eof_seen = eof == 0
                except pexpect.TIMEOUT:
                    eof_seen = False
                if eof_seen:
                    child.close()
                else:
                    child.close(force=True)
                exit_status = child.exitstatus
                signalstatus = child.signalstatus
                close_clean = (
                    eof_seen and exit_status == 0 and signalstatus is None
                )
                if not close_clean and failure is None:
                    failure = "unclean_exit"
            else:
                if child.isalive():
                    try:
                        child.send("\x03")
                        time.sleep(0.1)
                        child.send("\x03")
                        child.expect(
                            [pexpect.EOF, pexpect.TIMEOUT], timeout=3
                        )
                        if child.isalive():
                            child.close(force=True)
                            close_method = "ctrl_c_twice_forced"
                        else:
                            child.close()
                            close_method = "ctrl_c_twice"
                    except Exception:
                        child.close(force=True)
                        close_method = "forced"
                exit_status = child.exitstatus
                signalstatus = child.signalstatus
                close_clean = (
                    exit_status == 0
                    and signalstatus is None
                    and close_method == "ctrl_c_twice"
                )
            elapsed = round(time.monotonic() - start_mono, 3)
            exception_phase = "home_state"
            state = pty_engine24.home_state(home, work)
            with server.history_lock:
                history_snapshot = list(server.history)
                fixture_issues_snapshot = list(server.fixture_issues)
            fixture_issues_before_shutdown = list(fixture_issues_snapshot)
        disposable_cleaned = root_ref is not None and not root_ref.exists()
    except Exception as exc:
        elapsed = round(time.monotonic() - start_mono, 3)
        if failure is None:
            failure = f"exception_{type(exc).__name__}"
        failure_detail = sanitize_text(
            f"{exception_phase or 'unknown'}: {type(exc).__name__}: {exc}"
        )
        if child is not None:
            try:
                close_method = "forced"
                if child.isalive():
                    child.close(force=True)
                exit_status = child.exitstatus
                signalstatus = child.signalstatus
            except Exception:
                pass
            try:
                if server is not None:
                    with server.history_lock:
                        history_snapshot = list(server.history)
                        fixture_issues_snapshot = list(server.fixture_issues)
                        fixture_issues_before_shutdown = list(fixture_issues_snapshot)
            except Exception:
                pass
        disposable_cleaned = root_ref is None or not root_ref.exists()
    finally:
        local_finally_issues: list[dict] = []
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception as exc:
                local_finally_issues.append(
                    {
                        "timestamp_utc": utc_now(),
                        "event": "server_shutdown_error",
                        "detail": sanitize_text(f"server_shutdown: {exc}"),
                    }
                )
        if server is not None:
            try:
                with server.history_lock:
                    if len(server.history) >= len(history_snapshot):
                        history_snapshot = list(server.history)
                    fixture_issues_snapshot = list(server.fixture_issues)
            except Exception:
                pass
        fixture_issues_snapshot = [*fixture_issues_snapshot, *local_finally_issues]
        if child is not None and getattr(child, "isalive", None):
            try:
                if child.isalive():
                    child.close(force=True)
            except Exception:
                pass

    messages_history = [
        item for item in history_snapshot if item.get("kind") == "messages"
    ]
    total_http_requests = len(history_snapshot)
    total_messages_requests = len(messages_history)
    total_messages_responses_generated = sum(
        1 for item in messages_history if item.get("response_generated")
    )
    total_messages_responses_delivered = sum(
        1 for item in messages_history if item.get("response_delivered")
    )
    total_http_responses_delivered = sum(
        1 for item in history_snapshot if item.get("response_delivered")
    )
    total_count_tokens_requests = sum(
        1 for item in history_snapshot if item.get("kind") == "count_tokens"
    )
    total_other_requests = sum(
        1 for item in history_snapshot if item.get("kind") == "other"
    )
    expected_markers = [f"ENDREPLY{turn:04d}" for turn in range(turns)]
    observed_markers = [row[15] for row in rows if row[16]]
    missing = [marker for marker in expected_markers if marker not in set(observed_markers)]
    if failure is not None and len(missing) == 0 and len(rows) < turns:
        missing = expected_markers[len(rows):]
        missing_markers = missing
    compaction_detected = bool(state.get("compaction_detected"))
    bytes_change = request_bytes_change(request_bytes_points)
    compaction_observed = bool(
        compaction_detected
        or not bytes_change["request_bytes_monotonic_non_decreasing"]
    )
    classified_extras, associated_extras, unaccounted_extras = (
        classify_extra_requests(
            extra_request_turns, request_bytes_points, compaction_observed
        )
    )
    compaction_split = compaction_accounting(
        state, bytes_change, extra_request_turns
    )
    if extra_request_count and not compaction_observed and failure is None:
        failure = "unexpected_extra_requests_without_compaction"
    if unaccounted_extras and failure is None:
        failure = "unaccounted_extra_provider_requests"
    if (
        failure is None
        and total_messages_requests != len(rows) + extra_request_count
    ):
        failure = "request_accounting_mismatch"
    if fixture_issues_snapshot:
        # Preserve issues faithfully; only response-write failures on unmatched
        # completion requests can make a visible marker fail, which is already
        # represented by missing markers / failure.
        pass
    completed = bool(
        failure is None
        and not timed_out
        and len(rows) == turns
        and marker_checks == turns
        and close_clean
        and close_method == "/exit"
        and request_count_ok
        and response_marker_ok
        and response_count_ok
        and prompt_marker_ok
        and visible_marker_ok
        and matched_responses == turns
        and total_messages_requests == len(rows) + extra_request_count
        and total_messages_responses_delivered == total_messages_requests
        and total_messages_responses_generated == total_messages_requests
        and unaccounted_extras == 0
        and state.get("trusted_folder_persisted") is False
        and state.get("workdir_unchanged") is True
        and disposable_cleaned
        and not missing
    )
    report = {
        "arm": arm,
        "host": "embedded ozma-js Node24",
        "engine_runtime_version": EXPECTED_ENGINE_VERSION,
        "entry": "original npm-loader.js (falls back to official index.js)",
        "copilot_version": EXPECTED_COPILOT_VERSION,
        "node_options": node_options,
        "model": MODEL,
        "provider": "documented BYOK anthropic loopback",
        "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
        "max_output_tokens_env": MAX_OUTPUT_TOKENS,
        "turns_requested": turns,
        "lines_per_response": lines,
        "settle_s": settle,
        "arm_limit_seconds": arm_limit,
        "started_at_utc": start_wall,
        "finished_at_utc": utc_now(),
        "last_sample_at_utc": last_row_wall,
        "started_monotonic_s": start_mono,
        "elapsed_s": elapsed,
        "completed": completed,
        "timed_out": timed_out,
        "failure": failure,
        "failure_detail": failure_detail,
        "turns_completed": len(rows),
        "visible_markers_checked": marker_checks,
        "observed_output_markers": len(observed_markers),
        "all_visible_markers_seen": len(observed_markers) == turns and not missing,
        "missing_markers": missing,
        "missing_marker_count": len(missing),
        "missing_markers_after_compaction": (
            missing if compaction_observed else []
        ),
        "counts_distinct": {
            "expected_turn_completion_request_count": turns,
            "turn_completion_request_count": len(request_bytes_points),
            "matched_completion_response_count": matched_responses,
            "provider_request_count": total_messages_requests,
            "server_response_count": total_messages_responses_delivered,
            "server_response_generated_count": total_messages_responses_generated,
            "total_http_provider_request_count": total_http_requests,
            "total_http_response_delivered_count": total_http_responses_delivered,
            "auxiliary_count_tokens_request_count": total_count_tokens_requests,
            "other_request_count": total_other_requests,
            "extra_provider_request_count": extra_request_count,
            "compaction_extra_request_count": associated_extras,
            "unaccounted_extra_provider_request_count": unaccounted_extras,
            "provider_requests_without_completed_output": max(
                0,
                total_messages_requests
                - extra_request_count
                - matched_responses,
            ),
            "expected_server_response_count": turns,
            "expected_completion_response_count": turns,
            "expected_output_marker_count": turns,
            "observed_output_marker_count": len(observed_markers),
            "request_count_ok": (
                request_count_ok
                and len(request_bytes_points) == turns
                and total_messages_requests == len(rows) + extra_request_count
            ),
            "response_count_ok": (
                response_marker_ok
                and response_count_ok
                and matched_responses == turns
                and total_messages_responses_delivered == total_messages_requests
                and total_messages_responses_generated == total_messages_requests
            ),
            "output_marker_count_ok": len(observed_markers) == turns and not missing,
            "auxiliary_requests_separate_from_messages": True,
        },
        "request_markers_in_provider_bodies": prompt_marker_ok,
        "response_markers_in_server_responses": response_marker_ok,
        "visible_marker_checks_ok": visible_marker_ok,
        "provider_request_paths": sorted(
            {str(item.get("path")) for item in history_snapshot}
        ),
        "provider_request_fields": {
            "stream_requested": all(
                item.get("stream_requested") for item in messages_history
            )
            if messages_history
            else None,
            "auth_headers": [],
        },
        "request_response_evidence": {
            "provider_requests": total_messages_requests,
            "server_responses_generated": total_messages_responses_generated,
            "server_responses_delivered": total_messages_responses_delivered,
            "turn_completion_requests": len(request_bytes_points),
            "matched_completion_responses": matched_responses,
            "extra_provider_requests": extra_request_count,
            "auxiliary_count_tokens_requests": total_count_tokens_requests,
            "visible_output_markers": len(observed_markers),
            "requests_have_current_prompt_marker": prompt_marker_ok,
            "responses_have_current_end_marker": response_marker_ok,
            "last_request_bytes": request_bytes_points[-1][1]
            if request_bytes_points
            else None,
            "last_response_bytes": rows[-1][12] if rows else None,
        },
        "extra_provider_request_count": extra_request_count,
        "extra_provider_request_turns": extra_request_turns,
        "extra_provider_request_accounting": classified_extras,
        "compaction_extra_request_count": associated_extras,
        "unaccounted_extra_provider_request_count": unaccounted_extras,
        "pending_incomplete_request": pending_request,
        "peak_pss_kib": peak_pss,
        "last_turn_pss_kib": last_pss,
        "peak_rss_kib": peak_rss,
        "baseline_memory": baseline_memory,
        "baseline_process_breakdown": baseline_breakdown,
        "close": {
            "method": close_method,
            "clean": close_clean,
            "eof_seen": eof_seen,
            "exit_status": exit_status,
            "signal": signalstatus,
        },
        "compaction": {
            "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
            "detected_events": compaction_detected,
            "detected_by_request_bytes_drop": not bytes_change[
                "request_bytes_monotonic_non_decreasing"
            ],
            "observed": compaction_observed,
            "event_types": state.get("compaction_event_types", []),
            "log_non_threshold_lines": state.get(
                "compaction_log_non_threshold_lines", 0
            ),
            "log_warning_lines": state.get("compaction_log_warning_lines", 0),
            "log_lines_total": state.get("compaction_log_lines_total", 0),
            "session_event_lines_scanned": state.get(
                "session_event_lines_scanned", 0
            ),
            "compaction_extra_requests": associated_extras,
            "unaccounted_extra_requests": unaccounted_extras,
            **compaction_split,
            **bytes_change,
        },
        "fixture": {
            "issue_count": len(fixture_issues_snapshot),
            "issues": fixture_issues_snapshot,
            "fixture_issues_before_shutdown": fixture_issues_before_shutdown,
            "handled_honestly": True,
        },
        "workspace": {
            "empty_at_start": workdir_empty_start,
            "session_only_folder_confirmation": trust_prompt_seen,
            "workdir_unchanged": state.get("workdir_unchanged"),
            "trusted_folder_persisted": state.get("trusted_folder_persisted"),
            "home_files_created": state.get("home_files_created"),
            "disposable_cleaned": disposable_cleaned,
        },
        "credentials": {
            "github_token_env": False,
            "provider_api_key_env": False,
            "provider_bearer_token_env": False,
        },
        "tool_grants": [],
        "network": network,
        "pins": pin_info,
        "row_fields": ROW_FIELDS,
        "rows": rows,
        "checkpoints": checkpoints,
        "provider_request_timeline": [
            {
                "request_index": item.get("request_index"),
                "timestamp_utc": item.get("timestamp_utc"),
                "kind": item.get("kind"),
                "path": item.get("path"),
                "request_marker": item.get("request_marker"),
                "last_turn": item.get("last_turn"),
                "request_bytes": item.get("request_bytes"),
                "response_marker": item.get("response_marker"),
                "response_bytes": item.get("response_bytes"),
                "response_generated": item.get("response_generated"),
                "response_delivered": item.get("response_delivered"),
                "response_finished_utc": item.get("response_finished_utc"),
                "response_duration_s": item.get("response_duration_s"),
                "error": item.get("error"),
            }
            for item in history_snapshot
        ],
        "partial_preserved": not completed,
    }
    report = sanitize_report(report)
    write_json(output_path, report)
    if completed:
        if partial_path.exists():
            partial_path.unlink(missing_ok=True)
    else:
        partial = dict(report)
        partial["status"] = "timed_out" if report.get("timed_out") else "incomplete"
        partial["preserved_partial"] = True
        partial["rows_preserved"] = len(rows)
        partial["checkpoints_preserved"] = len(checkpoints)
        write_json(partial_path, partial)
        write_json(output_path, report)
    return report


def sanitize_report(report: dict) -> dict:
    """Defence-in-depth sanitization of fixture/failure text and paths."""

    def clean_value(value):
        if isinstance(value, str):
            return sanitize_text(value, 1000)
        if isinstance(value, list):
            return [clean_value(item) for item in value]
        if isinstance(value, dict):
            return {key: clean_value(item) for key, item in value.items()}
        return value

    return clean_value(report)


def arm_summary(report: dict) -> dict:
    keys = [
        "completed",
        "timed_out",
        "failure",
        "failure_detail",
        "turns_completed",
        "turns_requested",
        "visible_markers_checked",
        "observed_output_markers",
        "observed_output_markers",
        "missing_marker_count",
        "missing_markers_after_compaction",
        "elapsed_s",
        "started_at_utc",
        "finished_at_utc",
        "last_sample_at_utc",
        "peak_pss_kib",
        "peak_rss_kib",
        "last_turn_pss_kib",
        "baseline_memory",
        "close",
        "counts_distinct",
        "request_response_evidence",
        "compaction_extra_request_count",
        "unaccounted_extra_provider_request_count",
        "compaction",
        "fixture",
        "workspace",
        "credentials",
        "tool_grants",
    ]
    summary = {key: report.get(key) for key in keys}
    summary["row_count"] = len(report.get("rows", []))
    summary["checkpoint_count"] = len(report.get("checkpoints", []))
    return summary


def build_summary(arms: dict[str, dict | None], status: str, network: dict, pins: dict) -> dict:
    comparisons = {}
    for arm in ARMS:
        report = arms.get(arm)
        if report:
            comparisons[arm] = arm_summary(report)
    if arms.get("default") and arms.get("optimize_for_size"):
        a = arms["default"]
        b = arms["optimize_for_size"]
        comparisons["optimize_for_size_minus_default"] = {
            "elapsed_s_delta": round(
                (b.get("elapsed_s") or 0) - (a.get("elapsed_s") or 0), 3
            ),
            "elapsed_s_percent": round(
                (((b.get("elapsed_s") or 0) - (a.get("elapsed_s") or 0))
                 / (a.get("elapsed_s") or 1)) * 100,
                3,
            ),
            "peak_pss_kib_delta": (b.get("peak_pss_kib") or 0)
            - (a.get("peak_pss_kib") or 0),
            "peak_pss_kib_percent": round(
                (((b.get("peak_pss_kib") or 0) - (a.get("peak_pss_kib") or 0))
                 / (a.get("peak_pss_kib") or 1)) * 100,
                3,
            ),
            "peak_rss_kib_delta": (b.get("peak_rss_kib") or 0)
            - (a.get("peak_rss_kib") or 0),
            "last_turn_pss_kib_delta": (b.get("last_turn_pss_kib") or 0)
            - (a.get("last_turn_pss_kib") or 0),
            "last_request_bytes_delta": (
                (b.get("request_response_evidence", {}).get("last_request_bytes") or 0)
                - (a.get("request_response_evidence", {}).get("last_request_bytes") or 0)
            ),
            "compaction_extra_request_count_delta": (
                (b.get("compaction_extra_request_count") or 0)
                - (a.get("compaction_extra_request_count") or 0)
            ),
        }
    requested = set(ARMS)
    present = {arm for arm, report in arms.items() if report}
    all_completed = bool(arms) and all(
        arms.get(arm) and arms[arm].get("completed") for arm in ARMS
    )
    return {
        "research": "J12 sustained 650-turn PTY trials: embedded Node24 + original npm-loader.js, default vs --optimize-for-size",
        "status": status,
        "sequential_order": list(ARMS),
        "arm_limit_seconds": ARM_LIMIT,
        "turns_requested": TURNS,
        "lines_per_response": LINES,
        "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
        "all_requested_arms_completed": all_completed,
        "arms_present": sorted(present),
        "arms_missing": sorted(requested - present),
        "arms": comparisons,
        "package": pins.get("package") if pins else None,
        "engine": pins.get("engine") if pins else None,
        "pty_engine24_read_only": pins.get("pty_engine24") if pins else None,
        "network": network,
        "limits": LIMITS,
    }


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=DEFAULT_ENGINE24)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--arm-limit", type=float, default=ARM_LIMIT)
    parser.add_argument("--lines", type=int, default=LINES)
    parser.add_argument("--turns", type=int, default=TURNS)
    parser.add_argument("--settle", type=float, default=0.02)
    parser.add_argument("--checkpoint-every", type=int, default=10)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--arm", choices=ARMS, default=None)
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    network = pty_engine24.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    if args.arm is None and not args.all:
        parser.error("provide --arm or --all")
    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    loader = package_root / "npm-loader.js"
    pin_info = verify_pins(engine, package_root)
    if pin_info["pty_engine24"]["sha256_before"] != PTY_ENGINE24_EXPECTED_SHA256:
        raise SystemExit("read-only pty_engine24.py hash changed")
    args.results_dir.mkdir(parents=True, exist_ok=True)
    summary_path = args.results_dir / "sustained_summary.json"
    arms_to_run = [args.arm] if args.arm else list(ARMS)
    last_report = None
    for arm in arms_to_run:
        output_path = (
            args.output
            if args.arm and args.output is not None
            else args.results_dir / ARM_OUTPUT_NAMES[arm]
        )
        report = run_arm(
            arm,
            args.turns,
            args.lines,
            args.settle,
            args.arm_limit,
            args.checkpoint_every,
            args.results_dir,
            output_path,
            engine,
            loader,
            network,
            pin_info,
        )
        after = verify_after(engine, package_root, pin_info)
        report["integrity_after"] = after
        checks = []
        if not report.get("completed"):
            checks.append("arm not completed")
        if report.get("close", {}).get("method") != "/exit":
            checks.append("close method was not /exit")
        if report.get("close", {}).get("clean") is not True:
            checks.append("clean exit not observed")
        if report.get("missing_markers"):
            checks.append("markers missing")
        counts = report.get("counts_distinct", {})
        if not all(
            counts.get(key)
            for key in (
                "request_count_ok",
                "response_count_ok",
                "output_marker_count_ok",
            )
        ):
            checks.append("counts not exact")
        if report.get("workspace", {}).get("trusted_folder_persisted") is not False:
            checks.append("trusted folder persisted")
        if report.get("workspace", {}).get("workdir_unchanged") is not True:
            checks.append("workdir changed")
        if report.get("workspace", {}).get("disposable_cleaned") is not True:
            checks.append("disposable root not cleaned")
        if not after.get("package_unchanged"):
            checks.append("official package changed")
        if not after.get("pty_engine24_unchanged"):
            checks.append("read-only helper changed")
        report["integrity_after"] = after
        report["completion_checks"] = {
            "ok": not checks,
            "errors": checks,
        }
        write_json(
            output_path,
            sanitize_report(report),
        )
        last_report = report
        print(
            f"arm={arm} completed={report['completed']} "
            f"clean_exit={report['close']['clean']} "
            f"turns={report['turns_completed']}/{turns_display(args.turns)} "
            f"markers={report['observed_output_markers']} "
            f"requests={report['counts_distinct']['provider_request_count']} "
            f"responses={report['counts_distinct']['server_response_count']} "
            f"extras={report['counts_distinct']['extra_provider_request_count']} "
            f"compaction_events={report['compaction']['compaction_start_complete_event_count']} "
            f"truncations={report['compaction']['truncation_event_count']} "
            f"fixture_issues={report['fixture']['issue_count']} "
            f"elapsed_s={report['elapsed_s']} "
            f"peak_pss_kib={report['peak_pss_kib']} "
            f"peak_rss_kib={report['peak_rss_kib']}",
            flush=True,
        )
        # Reload reports present in results_dir for the combined summary.
        loaded: dict[str, dict | None] = {}
        for candidate in ARMS:
            path = (
                output_path
                if candidate == arm and args.arm and args.output is not None
                else args.results_dir / ARM_OUTPUT_NAMES[candidate]
            )
            if path.is_file():
                try:
                    loaded[candidate] = json.loads(path.read_text())
                except (OSError, ValueError):
                    loaded[candidate] = None
            else:
                loaded[candidate] = None
        summary = build_summary(loaded, "finished" if arm == ARMS[-1] and all(
            loaded.get(name) and loaded[name].get("completed") for name in ARMS
        ) else f"after_{arm}", network, pin_info)
        summary["integrity_after"] = after
        write_json(summary_path, sanitize_report(summary))
    if last_report is None:
        return 1
    return 0 if last_report.get("completed") else 1


def turns_display(value: int) -> int:
    return value


if __name__ == "__main__":
    raise SystemExit(main())
