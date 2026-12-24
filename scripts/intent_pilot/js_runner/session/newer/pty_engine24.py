#!/usr/bin/env python3
"""Matched 100-turn PTY arms on embedded Node 24 via original npm-loader.js.

Separate short experiment under session/newer only; original 18-minute
time-limited reports are left intact. Runs the official Copilot 1.0.63
npm-loader.js (which falls back to official index.js under Node 24 because
optional native packages are omitted) through the embedded Node 24 ozma-js
host in a private user/network namespace with only loopback, disposable empty
work directory and disposable HOME, documented account-free BYOK environment,
no credentials and no tool grants.

Two matched arms (100 turns, 1000 generated lines per reply):
  loader_default   original npm-loader.js with no extra Node options
  loader_optimize  original npm-loader.js with --optimize-for-size

Each arm is capped at 12 minutes, requires exact marker counts and clean /exit,
records separate provider request and generated/visible response evidence,
uses COPILOT_PROVIDER_MAX_PROMPT_TOKENS=1000000 (to exercise compaction if
supported), and writes incremental checkpoints and preserved partial results.
"""

from __future__ import annotations

import argparse
import errno
import hashlib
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
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
DEFAULT_PACKAGE = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
DEFAULT_LOADER = DEFAULT_PACKAGE / "npm-loader.js"
DEFAULT_ENGINE24 = Path(
    "/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js"
)
MODEL = "claude-sonnet-4.6"
LINES = 1000
TURNS = 100
ARM_LIMIT = 12 * 60
MAX_PROMPT_TOKENS = 1_000_000
MAX_OUTPUT_TOKENS = 32_000
EXPECTED_LOADER_SHA256 = (
    "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b"
)
EXPECTED_INDEX_SHA256 = (
    "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d"
)
EXPECTED_APP_SHA256 = (
    "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03"
)
EXPECTED_COPILOT_VERSION = "1.0.63"
EXPECTED_ENGINE_VERSION = "v24.22.1"
ARMS = ("loader_default", "loader_optimize")
ROW_FIELDS = [
    "turn",
    "request_marker",
    "request_marker_in_body",
    "new_requests",
    "extra_requests_this_turn",
    "request_bytes",
    "response_marker",
    "response_bytes",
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
    "Separate short experiment under session/newer; original 18-minute time-limited reports were not edited or restarted.",
    "No credentials, GitHub login/token, provider API key/bearer token, ambient user state or tool grants were used.",
    "Folder confirmation was session-only 'Yes' in a disposable empty directory; synthetic replies are text only and no tool actions were exercised.",
    "Each 100-turn arm is capped at 12 minutes and requires clean /exit plus exact marker counts; incomplete or timed-out arms are not claimed complete.",
    "Synthetic loopback model is deterministic and Anthropic Messages-format; no real inference or production performance claim follows.",
    "Network denial applies only to this probe's private user/network namespace.",
    "Results apply only to this pinned Linux x86-64 official 1.0.63 package and embedded Node 24 host.",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_digest(root: Path) -> tuple[str, int]:
    digest = hashlib.sha256()
    count = 0
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        rel = path.relative_to(root).as_posix()
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(sha256_file(path).encode("ascii"))
        digest.update(b"\n")
        count += 1
    return digest.hexdigest(), count


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce network denial")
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


def bring_loopback_up() -> None:
    candidates = [shutil.which("ip"), "/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip"]
    ip = next((p for p in candidates if p and Path(p).exists()), None)
    if ip:
        subprocess.run(
            [ip, "link", "set", "lo", "up"],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        return
    import fcntl
    import struct

    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        request = struct.pack("16sh", b"lo", 0)
        flags = struct.unpack("16sh", fcntl.ioctl(sock, 0x8913, request))[1]
        fcntl.ioctl(sock, 0x8914, struct.pack("16sh", b"lo", flags | 0x1))
    finally:
        sock.close()


def network_interfaces() -> list[str]:
    lines = Path("/proc/net/dev").read_text().splitlines()[2:]
    names = []
    for line in lines:
        if ":" in line:
            names.append(line.split(":", 1)[0].strip())
    return sorted(name for name in names if name)


def default_route_present() -> bool:
    try:
        for line in Path("/proc/net/route").read_text().splitlines()[1:]:
            cols = line.split()
            if len(cols) >= 2 and cols[1] == "00000000":
                return True
    except OSError:
        pass
    return False


def loopback_connect_works() -> bool:
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        listener.settimeout(1)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]
        client.settimeout(1)
        return client.connect_ex(("127.0.0.1", port)) == 0
    finally:
        client.close()
        listener.close()


def external_connect_result() -> tuple[int, str]:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        sock.settimeout(0.5)
        code = sock.connect_ex(("192.0.2.1", 443))
        return code, errno.errorcode.get(code, str(code))
    finally:
        sock.close()


def enforce_network_policy() -> dict:
    bring_loopback_up()
    interfaces = network_interfaces()
    default_route = default_route_present()
    loopback_ok = loopback_connect_works()
    code, code_name = external_connect_result()
    external_denied = code != 0
    if interfaces != ["lo"]:
        raise RuntimeError(f"unexpected network interfaces: {interfaces!r}")
    if default_route:
        raise RuntimeError("default route present in isolated namespace")
    if not loopback_ok:
        raise RuntimeError("loopback connection failed in isolated namespace")
    if not external_denied:
        raise RuntimeError("external connection unexpectedly succeeded")
    return {
        "method": "unshare --user --net network namespace; only loopback up",
        "interfaces": interfaces,
        "default_route_present": default_route,
        "loopback_connect": "allowed" if loopback_ok else "denied",
        "external_connect": "denied" if external_denied else "allowed",
        "external_probe_errno": code_name,
        "proxies": "loopback-closed 127.0.0.1:1 with loopback NO_PROXY",
        "credentials_in_child_env": False,
        "ambient_env_forwarded": False,
    }


@contextmanager
def disposable():
    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-engine24-", dir=base))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def child_env(root: Path, home: Path, endpoint: str) -> dict[str, str]:
    env = {
        "HOME": str(home),
        "TMPDIR": str(root),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "127.0.0.1,localhost",
        "COPILOT_PROVIDER_BASE_URL": endpoint,
        "COPILOT_PROVIDER_TYPE": "anthropic",
        "COPILOT_MODEL": MODEL,
        "COPILOT_PROVIDER_MAX_PROMPT_TOKENS": str(MAX_PROMPT_TOKENS),
        "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS": str(MAX_OUTPUT_TOKENS),
    }
    for key in (
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "COPILOT_GITHUB_TOKEN",
        "GITHUB_PERSONAL_ACCESS_TOKEN",
        "COPILOT_PROVIDER_API_KEY",
        "COPILOT_PROVIDER_BEARER_TOKEN",
    ):
        if key in env:
            raise RuntimeError(f"credential variable unexpectedly set: {key}")
    return env


def synthetic_reply(turn: int, lines: int) -> str:
    body = "".join(
        f'const record_{turn}_{j} = {{name:"sample", count:{j * 13}}};\n'
        for j in range(lines)
    )
    return f"```ts\n{body}```\nENDREPLY{turn:04d}"


class SessionModel(BaseHTTPRequestHandler):
    """Streaming Anthropic Messages model derived from earlier context.py format."""

    def log_message(self, *_args):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length else b""
        markers = re.findall(rb"CTXMARK_(\d{4})", body)
        turn = int(markers[-1]) if markers else None
        request_marker = f"CTXMARK_{turn:04d}" if turn is not None else None
        request_marker_in_body = bool(
            request_marker and request_marker.encode() in body
        )
        reply = (
            synthetic_reply(turn, self.server.lines)
            if turn is not None
            else self.server.fallback_reply
        )
        response_marker = f"ENDREPLY{turn:04d}" if turn is not None else None
        usage = {
            "input_tokens": max(1, len(body) // 4),
            "output_tokens": max(2, len(reply) // 4),
        }
        answer = {
            "id": "msg_" + str(len(self.server.history) + 1),
            "type": "message",
            "role": "assistant",
            "model": MODEL,
            "content": [{"type": "text", "text": reply}],
            "stop_reason": "end_turn",
            "stop_sequence": None,
            "usage": usage,
        }
        stream_requested = b'"stream":true' in body
        response_bytes = len(reply)
        record = {
            "path": self.path,
            "request_bytes": length,
            "request_markers_in_body": len(markers),
            "request_marker": request_marker,
            "request_marker_in_body": request_marker_in_body,
            "last_turn": turn,
            "stream_requested": stream_requested,
            "response_marker": response_marker,
            "response_bytes": response_bytes,
            "response_generated": True,
            "status": 200,
        }
        with self.server.history_lock:
            self.server.history.append(record)
        try:
            if "count_tokens" in self.path:
                data = json.dumps({"input_tokens": usage["input_tokens"]}).encode()
                kind = "application/json"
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
                kind = "text/event-stream"
            else:
                data = json.dumps(answer).encode()
                kind = "application/json"
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except (BrokenPipeError, ConnectionResetError):
            pass


@contextmanager
def model_server(lines: int):
    server = ThreadingHTTPServer(("127.0.0.1", 0), SessionModel)
    server.lines = lines
    server.history = []
    server.history_lock = threading.Lock()
    server.fallback_reply = "OK"
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def whole_tree_memory(root: psutil.Process) -> dict:
    try:
        procs = [root, *root.children(recursive=True)]
    except psutil.Error:
        procs = [root]
    totals = {
        "processes": 0,
        "pss_kib": 0,
        "pss_anon_kib": 0,
        "pss_file_kib": 0,
        "rss_kib": 0,
    }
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
        totals["processes"] += 1
        totals["pss_kib"] += values.get("Pss", 0)
        totals["pss_anon_kib"] += values.get("Pss_Anon", 0)
        totals["pss_file_kib"] += values.get("Pss_File", 0)
        totals["rss_kib"] += values.get("Rss", 0)
    return totals


def compaction_observation(home: Path) -> dict:
    event_types: list[str] = []
    event_total = 0
    event_type_counts: dict[str, int] = {}
    for path in sorted(home.rglob("events.jsonl")):
        try:
            with path.open(encoding="utf-8", errors="replace") as stream:
                for line in stream:
                    event_total += 1
                    try:
                        item = json.loads(line)
                    except ValueError:
                        continue
                    kind = item.get("type") if isinstance(item, dict) else None
                    if not isinstance(kind, str):
                        continue
                    if kind in (
                        "session.compaction_start",
                        "session.compaction_complete",
                        "session.truncation",
                    ) or "compact" in kind.lower() or "truncat" in kind.lower():
                        event_types.append(kind)
                        event_type_counts[kind] = event_type_counts.get(kind, 0) + 1
        except OSError:
            continue
    log_compaction_lines = 0
    log_compaction_warnings = 0
    log_compaction_performed = 0
    for path in sorted(home.rglob("*.log")):
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for line in text.splitlines():
            low = line.lower()
            if "compact" in low or "truncat" in low:
                log_compaction_lines += 1
                if "below threshold" not in low:
                    log_compaction_performed += 1
                if any(
                    marker in low
                    for marker in (
                        "compaction started",
                        "compaction completed",
                        "auto-compact",
                        "compacting",
                        "truncating",
                    )
                ):
                    log_compaction_warnings += 1
    compaction_events = len(event_types)
    return {
        "compaction_events": compaction_events,
        "compaction_event_types": sorted(set(event_types)),
        "compaction_event_counts": event_type_counts,
        "compaction_detected": compaction_events > 0 or log_compaction_warnings > 0,
        "compaction_log_non_threshold_lines": log_compaction_performed,
        "compaction_log_lines_total": log_compaction_lines,
        "compaction_log_warning_lines": log_compaction_warnings,
        "session_event_lines_scanned": event_total,
    }


def home_state(home: Path, work: Path) -> dict:
    files = [p for p in home.rglob("*") if p.is_file()]
    config_path = home / ".copilot" / "config.json"
    config = {}
    if config_path.is_file():
        try:
            config = json.loads(config_path.read_text())
        except (OSError, ValueError):
            config = {}
    trusted = False
    if isinstance(config, dict):
        trusted = bool(config.get("trustedFolders") or config.get("trusted_folders"))
    return {
        "home_files_created": len(files),
        "trusted_folder_persisted": trusted,
        "workdir_unchanged": not any(work.iterdir()),
        **compaction_observation(home),
    }


def runtime_version(engine: Path) -> str:
    root = Path(tempfile.mkdtemp(prefix="ozma-engine24-ver-", dir="/tmp/opencode"))
    try:
        home = root / "home"
        home.mkdir()
        proc = subprocess.run(
            [str(engine), "--version"],
            env={
                "HOME": str(home),
                "TMPDIR": str(root),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
            },
            cwd=str(root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=15,
            text=True,
        )
        if proc.returncode != 0:
            raise RuntimeError("engine version probe failed")
        return proc.stdout.strip()
    finally:
        shutil.rmtree(root, ignore_errors=True)


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(path)


def arm_summary(report: dict) -> dict:
    summary = {k: v for k, v in report.items() if k != "rows"}
    summary["row_count"] = len(report.get("rows", []))
    return summary


def request_bytes_change(points: list[tuple[int, int]]) -> dict:
    drops = []
    max_drop = 0
    prev = None
    for turn, size in points:
        if prev is not None and size < prev[1]:
            drop = prev[1] - size
            drops.append(
                {
                    "turn": turn,
                    "from_turn": prev[0],
                    "from_bytes": prev[1],
                    "to_bytes": size,
                    "drop_bytes": drop,
                }
            )
            max_drop = max(max_drop, drop)
        prev = (turn, size)
    return {
        "request_bytes_monotonic_non_decreasing": len(drops) == 0,
        "request_bytes_drop_events": drops,
        "max_request_bytes_drop": max_drop,
        "first_request_bytes": points[0][1] if points else None,
        "last_request_bytes": points[-1][1] if points else None,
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
) -> dict:
    if arm == "loader_default":
        node_options: list[str] = []
    elif arm == "loader_optimize":
        node_options = ["--optimize-for-size"]
    else:
        raise ValueError(arm)
    if output_path is None:
        output_path = results_dir / f"engine24_{arm}.json"
    partial_path = output_path.with_name(f"engine24_{arm}.partial.json")
    start = time.monotonic()
    deadline = start + arm_limit
    rows: list[list] = []
    checkpoints: list[dict] = []
    pending_request: dict | None = None
    missing_markers: list[str] = []
    child = None
    root_ref = None
    server = None
    server_ctx = None
    arm_error = None
    timed_out = False
    eof_seen = False
    close_method = None
    close_clean = False
    exit_status = None
    signalstatus = None
    trust_prompt_seen = False
    baseline_memory = None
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
    request_bytes_points: list[tuple[int, int]] = []
    peak_pss = 0
    peak_rss = 0
    last_pss = 0
    elapsed = 0.0
    workdir_empty_start = False
    try:
        with disposable() as (root, home, work):
            root_ref = root
            workdir_empty_start = not any(work.iterdir())
            server_ctx = model_server(lines)
            server = server_ctx.__enter__()
            endpoint = f"http://127.0.0.1:{server.server_port}"
            env = child_env(root, home, endpoint)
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
            idx = child.expect(
                ["Confirm folder trust", pexpect.EOF, pexpect.TIMEOUT],
                timeout=min(30, max(1, deadline - time.monotonic())),
            )
            if idx != 0:
                raise RuntimeError("trust_prompt_missing")
            trust_prompt_seen = True
            child.send("\r")
            child.expect(pexpect.TIMEOUT, timeout=0.5)
            baseline_memory = whole_tree_memory(proc)
            write_json(
                partial_path,
                {
                    "arm": arm,
                    "status": "running",
                    "turns_requested": turns,
                    "lines_per_response": lines,
                    "turns_completed": 0,
                    "elapsed_s": 0.0,
                    "rows": rows,
                    "checkpoints": checkpoints,
                },
            )
            child.delaybeforesend = 0.02
            for turn in range(turns):
                now = time.monotonic()
                if now >= deadline:
                    timed_out = True
                    arm_error = "arm_deadline_before_turn"
                    missing_markers.append(f"ENDREPLY{turn:04d}")
                    break
                remaining = deadline - now
                request_marker = f"CTXMARK_{turn:04d}"
                expected_marker = f"ENDREPLY{turn:04d}"
                start_requests = len(server.history)
                child.send(f"CTXMARK_{turn:04d} generate a sample")
                child.send("\r")
                try:
                    child.expect(
                        expected_marker,
                        timeout=min(60.0, max(0.2, remaining)),
                    )
                except pexpect.TIMEOUT:
                    arm_error = "marker_timeout"
                    timed_out = time.monotonic() >= deadline - 0.1
                    missing_markers.append(expected_marker)
                    # Preserve any provider request made for this incomplete turn.
                    with server.history_lock:
                        recent = list(server.history[start_requests:])
                    if recent:
                        pending_request = {
                            "turn": turn,
                            "request_marker": request_marker,
                            "requests": [
                                {
                                    "request_marker": item.get("request_marker"),
                                    "last_turn": item.get("last_turn"),
                                    "request_bytes": item.get("request_bytes"),
                                    "response_marker": item.get("response_marker"),
                                    "response_bytes": item.get("response_bytes"),
                                }
                                for item in recent
                            ],
                        }
                    break
                except pexpect.EOF:
                    arm_error = "process_eof_before_marker"
                    missing_markers.append(expected_marker)
                    break
                if settle > 0:
                    child.expect(
                        pexpect.TIMEOUT,
                        timeout=min(settle, max(0.01, deadline - time.monotonic())),
                    )
                mem = whole_tree_memory(proc)
                with server.history_lock:
                    recent = list(server.history[start_requests:])
                    total_requests = len(server.history)
                    total_responses = sum(
                        1 for item in server.history if item.get("response_generated")
                    )
                new_requests = len(recent)
                candidates = [
                    item
                    for item in recent
                    if item.get("last_turn") == turn
                    and item.get("request_marker") == request_marker
                    and item.get("request_marker_in_body") is True
                    and item.get("response_marker") == expected_marker
                    and item.get("response_generated") is True
                ]
                # When compaction occurs, the app may issue a summary/compaction
                # model call before the visible turn completion. Prefer the last
                # matching completion record (the normal turn response).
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
                            "requests": [
                                {
                                    "request_marker": item.get("request_marker"),
                                    "last_turn": item.get("last_turn"),
                                    "request_bytes": item.get("request_bytes"),
                                    "response_marker": item.get("response_marker"),
                                    "response_bytes": item.get("response_bytes"),
                                }
                                for item in extra_records
                            ],
                        }
                    )
                if new_requests < 1:
                    request_count_ok = False
                    if arm_error is None:
                        arm_error = "missing_provider_request"
                if not request_marker_present:
                    prompt_marker_ok = False
                    if arm_error is None:
                        arm_error = "prompt_marker_missing"
                if not response_matched:
                    response_marker_ok = False
                    response_count_ok = False
                    if arm_error is None:
                        arm_error = "response_marker_mismatch"
                else:
                    matched_responses += 1
                if not visible_ok:
                    visible_marker_ok = False
                    if arm_error is None:
                        arm_error = "visible_marker_missing"
                if request_marker_present:
                    request_bytes_points.append((turn, request_bytes))
                rows.append(
                    [
                        turn,
                        request_marker,
                        request_marker_present,
                        new_requests,
                        extra_this_turn,
                        request_bytes,
                        response_marker,
                        response_bytes,
                        total_responses,
                        expected_marker,
                        visible_ok,
                        mem["pss_kib"],
                        mem["pss_anon_kib"],
                        mem["pss_file_kib"],
                        mem["rss_kib"],
                        mem["processes"],
                    ]
                )
                marker_checks += 1
                peak_pss = max(peak_pss, mem["pss_kib"])
                peak_rss = max(peak_rss, mem["rss_kib"])
                last_pss = mem["pss_kib"]
                elapsed = round(time.monotonic() - start, 3)
                if (turn + 1) % checkpoint_every == 0 or turn + 1 == turns:
                    checkpoint = {
                        "turn": turn,
                        "turns_completed": turn + 1,
                        "request_total": total_requests,
                        "response_total": total_responses,
                        "elapsed_s": elapsed,
                        "pss_kib": mem["pss_kib"],
                        "rss_kib": mem["rss_kib"],
                        "processes": mem["processes"],
                        "last_request_bytes": request_bytes,
                    }
                    checkpoints.append(checkpoint)
                    write_json(
                        partial_path,
                        {
                            "arm": arm,
                            "status": "running",
                            "turns_requested": turns,
                            "lines_per_response": lines,
                            "turns_completed": turn + 1,
                            "elapsed_s": elapsed,
                            "last_marker": expected_marker,
                            "request_count_observed": total_requests,
                            "response_count_observed": total_responses,
                            "rows": rows,
                            "checkpoints": checkpoints,
                        },
                    )
                    print(
                        f"{arm}: turn={turn + 1}/{turns} requests={total_requests} "
                        f"responses={total_responses} request_bytes={request_bytes} "
                        f"pss_kib={mem['pss_kib']} elapsed_s={elapsed}",
                        flush=True,
                    )
                if arm_error is not None:
                    break
                if time.monotonic() >= deadline and turn + 1 < turns:
                    timed_out = True
                    arm_error = "arm_deadline_after_turn"
                    missing_markers.extend(
                        f"ENDREPLY{next_turn:04d}"
                        for next_turn in range(turn + 1, turns)
                    )
                    break

            completed_turns = len(rows)
            if arm_error is None and completed_turns == turns:
                close_method = "/exit"
                child.send("/exit")
                child.send("\r")
                try:
                    eof = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=20)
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
                if not close_clean and arm_error is None:
                    arm_error = "unclean_exit"
            else:
                if child.isalive():
                    try:
                        child.send("\x03")
                        time.sleep(0.1)
                        child.send("\x03")
                        child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=3)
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
            elapsed = round(time.monotonic() - start, 3)
            with server.history_lock:
                total_requests = len(server.history)
                total_responses = sum(
                    1 for item in server.history if item.get("response_generated")
                )
                history_for_summary = list(server.history)
            state = home_state(home, work)
            disposable_cleaned = False
        disposable_cleaned = not root_ref.exists() if root_ref else False
        expected_markers = [f"ENDREPLY{turn:04d}" for turn in range(turns)]
        observed_markers = [row[9] for row in rows if row[10]]
        missing = [m for m in expected_markers if m not in set(observed_markers)]
        extra_requests = max(0, total_requests - extra_request_count - len(rows))
        compaction_detected = bool(state.get("compaction_detected"))
        bytes_change = request_bytes_change(request_bytes_points)
        compaction_observed = bool(
            compaction_detected or not bytes_change["request_bytes_monotonic_non_decreasing"]
        )
        if extra_request_count and not compaction_observed and arm_error is None:
            arm_error = "unexpected_extra_requests_without_compaction"
        completed = (
            arm_error is None
            and not timed_out
            and len(rows) == turns
            and marker_checks == turns
            and close_clean
            and request_count_ok
            and response_count_ok
            and prompt_marker_ok
            and response_marker_ok
            and visible_marker_ok
            and matched_responses == turns
            and total_requests >= turns
            and total_responses == total_requests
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
            "completed": completed,
            "timed_out": timed_out,
            "failure": arm_error,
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
                "provider_request_count": total_requests,
                "expected_server_response_count": turns,
                "server_response_count": total_responses,
                "extra_provider_request_count": extra_request_count,
                "provider_requests_without_completed_output": extra_requests,
                "expected_completion_response_count": turns,
                "matched_completion_response_count": matched_responses,
                "expected_output_marker_count": turns,
                "observed_output_marker_count": len(observed_markers),
                "request_count_ok": request_count_ok
                and len(request_bytes_points) == turns,
                "response_count_ok": response_count_ok
                and matched_responses == turns
                and total_responses == total_requests,
                "output_marker_count_ok": len(observed_markers) == turns and not missing,
            },
            "request_markers_in_provider_bodies": prompt_marker_ok,
            "response_markers_in_server_responses": response_marker_ok,
            "visible_marker_checks_ok": visible_marker_ok,
            "provider_request_paths": sorted(
                {item.get("path") for item in history_for_summary}
            ),
            "provider_request_fields": {
                "stream_requested": all(
                    item.get("stream_requested") for item in history_for_summary
                )
                if history_for_summary
                else None,
                "auth_headers": [],
            },
            "request_response_evidence": {
                "provider_requests": total_requests,
                "server_responses_generated": total_responses,
                "turn_completion_requests": len(request_bytes_points),
                "matched_completion_responses": matched_responses,
                "extra_provider_requests": extra_request_count,
                "visible_output_markers": len(observed_markers),
                "requests_have_current_prompt_marker": prompt_marker_ok,
                "responses_have_current_end_marker": response_marker_ok,
                "last_request_bytes": request_bytes_points[-1][1]
                if request_bytes_points
                else None,
                "last_response_bytes": rows[-1][7] if rows else None,
            },
            "extra_provider_request_turns": extra_request_turns,
            "pending_incomplete_request": pending_request,
            "elapsed_s": elapsed,
            "peak_pss_kib": peak_pss,
            "last_turn_pss_kib": last_pss,
            "peak_rss_kib": peak_rss,
            "baseline_memory": baseline_memory,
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
                "events": state.get("compaction_events", 0),
                "event_types": state.get("compaction_event_types", []),
                "event_counts": state.get("compaction_event_counts", {}),
                "log_non_threshold_lines": state.get(
                    "compaction_log_non_threshold_lines", 0
                ),
                "log_warning_lines": state.get("compaction_log_warning_lines", 0),
                "log_lines_total": state.get("compaction_log_lines_total", 0),
                "session_event_lines_scanned": state.get(
                    "session_event_lines_scanned", 0
                ),
                **bytes_change,
            },
            "workspace": {
                "empty_at_start": workdir_empty_start,
                "session_only_folder_confirmation": trust_prompt_seen,
                "workdir_unchanged": state["workdir_unchanged"],
                "trusted_folder_persisted": state["trusted_folder_persisted"],
                "home_files_created": state["home_files_created"],
                "disposable_cleaned": disposable_cleaned,
            },
            "credentials": {
                "github_token_env": False,
                "provider_api_key_env": False,
                "provider_bearer_token_env": False,
            },
            "tool_grants": [],
            "network": network,
            "row_fields": ROW_FIELDS,
            "rows": rows,
            "checkpoints": checkpoints,
            "partial_preserved": not completed,
        }
    except Exception as exc:
        elapsed = round(time.monotonic() - start, 3)
        arm_error = f"exception_{type(exc).__name__}"
        if child is not None:
            try:
                close_method = "forced"
                if child.isalive():
                    child.close(force=True)
                exit_status = child.exitstatus
                signalstatus = child.signalstatus
            except Exception:
                pass
        state = {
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
        disposable_cleaned = root_ref is None or not root_ref.exists()
        total_requests = len(server.history) if server is not None else 0
        total_responses = (
            sum(1 for item in server.history if item.get("response_generated"))
            if server is not None
            else 0
        )
        bytes_change = request_bytes_change(request_bytes_points)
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
            "completed": False,
            "timed_out": timed_out,
            "failure": arm_error,
            "turns_completed": len(rows),
            "visible_markers_checked": marker_checks,
            "observed_output_markers": marker_checks,
            "all_visible_markers_seen": False,
            "missing_markers": missing_markers,
            "missing_marker_count": len(missing_markers),
            "missing_markers_after_compaction": [],
            "counts_distinct": {
                "expected_provider_request_count": turns,
                "provider_request_count": total_requests,
                "expected_server_response_count": turns,
                "server_response_count": total_responses,
                "expected_output_marker_count": turns,
                "observed_output_marker_count": marker_checks,
                "provider_requests_without_completed_output": max(
                    0, total_requests - len(rows)
                ),
                "request_count_ok": False,
                "response_count_ok": False,
                "output_marker_count_ok": False,
            },
            "request_markers_in_provider_bodies": prompt_marker_ok,
            "response_markers_in_server_responses": response_marker_ok,
            "visible_marker_checks_ok": visible_marker_ok,
            "provider_request_paths": [],
            "provider_request_fields": {"stream_requested": None, "auth_headers": []},
            "request_response_evidence": {
                "provider_requests": total_requests,
                "server_responses_generated": total_responses,
                "visible_output_markers": marker_checks,
                "requests_have_current_prompt_marker": prompt_marker_ok,
                "responses_have_current_end_marker": response_marker_ok,
            },
            "extra_provider_request_turns": extra_request_turns,
            "pending_incomplete_request": pending_request,
            "elapsed_s": elapsed,
            "peak_pss_kib": peak_pss,
            "last_turn_pss_kib": last_pss,
            "peak_rss_kib": peak_rss,
            "baseline_memory": baseline_memory,
            "close": {
                "method": close_method,
                "clean": close_clean,
                "eof_seen": eof_seen,
                "exit_status": exit_status,
                "signal": signalstatus,
            },
            "compaction": {
                "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
                "detected_events": False,
                "detected_by_request_bytes_drop": not bytes_change[
                    "request_bytes_monotonic_non_decreasing"
                ],
                "observed": False,
                "events": 0,
                "event_types": [],
                "event_counts": {},
                "log_non_threshold_lines": 0,
                "log_warning_lines": 0,
                "log_lines_total": 0,
                "session_event_lines_scanned": 0,
                **bytes_change,
            },
            "workspace": {
                "empty_at_start": workdir_empty_start,
                "session_only_folder_confirmation": trust_prompt_seen,
                "workdir_unchanged": state["workdir_unchanged"],
                "trusted_folder_persisted": state["trusted_folder_persisted"],
                "home_files_created": state["home_files_created"],
                "disposable_cleaned": disposable_cleaned,
            },
            "credentials": {
                "github_token_env": False,
                "provider_api_key_env": False,
                "provider_bearer_token_env": False,
            },
            "tool_grants": [],
            "network": network,
            "row_fields": ROW_FIELDS,
            "rows": rows,
            "checkpoints": checkpoints,
            "partial_preserved": True,
        }
    finally:
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass
    write_json(output_path, report)
    if report.get("completed"):
        if partial_path.exists():
            partial_path.unlink(missing_ok=True)
    else:
        partial = dict(report)
        partial["status"] = "timed_out" if report.get("timed_out") else "incomplete"
        partial["preserved_partial"] = True
        partial["rows_preserved"] = len(rows)
        partial["checkpoints_preserved"] = len(checkpoints)
        write_json(partial_path, partial)
    return report


def build_summary(arms: dict[str, dict], status: str, network: dict) -> dict:
    comparisons = {}
    for arm in ARMS:
        report = arms.get(arm)
        if not report:
            continue
        comparisons[arm] = {
            "completed": report.get("completed"),
            "timed_out": report.get("timed_out"),
            "failure": report.get("failure"),
            "turns_completed": report.get("turns_completed"),
            "turns_requested": report.get("turns_requested"),
            "elapsed_s": report.get("elapsed_s"),
            "peak_pss_kib": report.get("peak_pss_kib"),
            "peak_rss_kib": report.get("peak_rss_kib"),
            "last_turn_pss_kib": report.get("last_turn_pss_kib"),
            "close": report.get("close"),
            "counts_distinct": report.get("counts_distinct"),
            "compaction": report.get("compaction"),
            "request_response_evidence": report.get("request_response_evidence"),
            "missing_markers": report.get("missing_markers"),
            "partial_preserved": report.get("partial_preserved"),
        }
    if "loader_default" in arms and "loader_optimize" in arms:
        a = arms["loader_default"]
        b = arms["loader_optimize"]
        comparisons["optimize_minus_default"] = {
            "elapsed_s_delta": round(
                (b.get("elapsed_s") or 0) - (a.get("elapsed_s") or 0), 3
            ),
            "peak_pss_kib_delta": (b.get("peak_pss_kib") or 0)
            - (a.get("peak_pss_kib") or 0),
            "peak_rss_kib_delta": (b.get("peak_rss_kib") or 0)
            - (a.get("peak_rss_kib") or 0),
            "last_turn_pss_kib_delta": (b.get("last_turn_pss_kib") or 0)
            - (a.get("last_turn_pss_kib") or 0),
            "last_request_bytes_delta": (
                (b.get("request_response_evidence", {}).get("last_request_bytes") or 0)
                - (a.get("request_response_evidence", {}).get("last_request_bytes") or 0)
            ),
        }
    return {
        "research": "Matched 100-turn PTY arms: embedded Node24 + original npm-loader.js, default vs --optimize-for-size",
        "status": status,
        "sequential_order": list(ARMS),
        "arm_limit_seconds": ARM_LIMIT,
        "turns_requested": TURNS,
        "lines_per_response": LINES,
        "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
        "original_time_limited_reports_untouched": True,
        "all_requested_arms_completed": bool(arms)
        and all(report.get("completed") for report in arms.values()),
        "arms": comparisons,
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
    parser.add_argument("--settle", type=float, default=0.02)
    parser.add_argument("--checkpoint-every", type=int, default=10)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--arm", choices=ARMS, default=None)
    parser.add_argument("--turns", type=int, default=None)
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    network = enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    for path in (loader, index, app, package_root / "package.json"):
        if not path.is_file():
            raise SystemExit(f"missing expected official file: {path.name}")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != EXPECTED_COPILOT_VERSION:
        raise SystemExit("official package version is not 1.0.63")
    expected_hashes = {
        "loader": (loader, EXPECTED_LOADER_SHA256),
        "index": (index, EXPECTED_INDEX_SHA256),
        "app": (app, EXPECTED_APP_SHA256),
    }
    before_hashes = {}
    for name, (path, expected) in expected_hashes.items():
        digest = sha256_file(path)
        if digest != expected:
            raise SystemExit(f"official file hash mismatch: {name}")
        before_hashes[name] = digest
    tree_before, tree_count = tree_digest(package_root)
    engine_version = runtime_version(engine)
    if engine_version != EXPECTED_ENGINE_VERSION:
        raise SystemExit(f"unexpected embedded Node version: {engine_version}")
    engine_sha = sha256_file(engine)
    args.results_dir.mkdir(parents=True, exist_ok=True)
    summary_path = args.results_dir / "engine24_summary.json"

    def check_callback(report: dict) -> tuple[bool, list[str]]:
        errors = []
        if not report.get("completed"):
            errors.append("arm not completed")
        if not report.get("close", {}).get("clean"):
            errors.append("clean /exit not observed")
        if report.get("close", {}).get("method") != "/exit":
            errors.append("close method was not /exit")
        if report.get("missing_markers"):
            errors.append("markers missing")
        counts = report.get("counts_distinct", {})
        if not all(
            [
                counts.get("request_count_ok"),
                counts.get("response_count_ok"),
                counts.get("output_marker_count_ok"),
            ]
        ):
            errors.append("counts not exact")
        if report.get("workspace", {}).get("trusted_folder_persisted") is not False:
            errors.append("trusted folder persisted")
        if report.get("workspace", {}).get("workdir_unchanged") is not True:
            errors.append("workdir changed")
        if report.get("workspace", {}).get("disposable_cleaned") is not True:
            errors.append("disposable root not cleaned")
        return not errors, errors

    arms: dict[str, dict] = {}
    if args.arm is not None:
        if args.turns is None:
            parser.error("--turns is required with --arm")
        report = run_arm(
            args.arm,
            args.turns,
            args.lines,
            args.settle,
            args.arm_limit,
            args.checkpoint_every,
            args.results_dir,
            args.output,
            engine,
            loader,
            network,
        )
        ok, errors = check_callback(report)
        report["completion_checks"] = {"ok": ok, "errors": errors}
        write_json(
            args.output or args.results_dir / f"engine24_{args.arm}.json", report
        )
        return 0 if ok else 1

    # Run both matched 100-turn arms sequentially, default then optimize.
    for arm in ARMS:
        report = run_arm(
            arm,
            TURNS,
            args.lines,
            args.settle,
            args.arm_limit,
            args.checkpoint_every,
            args.results_dir,
            args.results_dir / f"engine24_{arm}.json",
            engine,
            loader,
            network,
        )
        ok, errors = check_callback(report)
        report["completion_checks"] = {"ok": ok, "errors": errors}
        write_json(args.results_dir / f"engine24_{arm}.json", report)
        arms[arm] = report
        status = "running_optimize" if arm == "loader_default" else "finished"
        if arm == "loader_default":
            status = "after_default"
        write_json(
            summary_path,
            build_summary(arms, status, network)
            | {
                "package": {
                    "version": EXPECTED_COPILOT_VERSION,
                    "loader_sha256": before_hashes["loader"],
                    "index_sha256": before_hashes["index"],
                    "app_sha256": before_hashes["app"],
                    "tree_sha256": tree_before,
                    "file_count": tree_count,
                },
                "engine": {
                    "runtime_version": engine_version,
                    "sha256": engine_sha,
                    "entry": "original npm-loader.js",
                },
            },
        )
        print(
            f"arm={arm} completed={report['completed']} clean_exit={report['close']['clean']} "
            f"turns_completed={report['turns_completed']}/{report['turns_requested']} "
            f"requests={report['counts_distinct']['provider_request_count']} "
            f"responses={report['counts_distinct']['server_response_count']} "
            f"markers={report['observed_output_markers']} "
            f"compaction_observed={report['compaction']['observed']} "
            f"elapsed_s={report['elapsed_s']}",
            flush=True,
        )
    after_hashes = {
        name: sha256_file(path) for name, (path, _expected) in expected_hashes.items()
    }
    tree_after, tree_count_after = tree_digest(package_root)
    untouched = (
        after_hashes == before_hashes
        and tree_after == tree_before
        and tree_count_after == tree_count
    )
    summary = build_summary(arms, "finished", network)
    summary.update(
        {
            "package": {
                "version": EXPECTED_COPILOT_VERSION,
                "loader_sha256": before_hashes["loader"],
                "index_sha256": before_hashes["index"],
                "app_sha256": before_hashes["app"],
                "tree_sha256": tree_before,
                "tree_sha256_after": tree_after,
                "file_count": tree_count,
                "unchanged": untouched,
            },
            "engine": {
                "runtime_version": engine_version,
                "sha256": engine_sha,
                "entry": "original npm-loader.js",
            },
            "requirements": {
                "clean_exit_required": all(
                    r.get("close", {}).get("method") == "/exit"
                    and r.get("close", {}).get("clean") is True
                    for r in arms.values()
                ),
                "exact_markers_required": all(
                    r.get("observed_output_markers") == TURNS
                    and not r.get("missing_markers")
                    for r in arms.values()
                ),
                "separate_request_response_evidence": True,
                "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
                "no_credentials_tools_external_access": True,
                "original_reports_untouched": True,
            },
            "all_requested_arms_completed": all(
                r.get("completed") for r in arms.values()
            ),
        }
    )
    summary["status"] = "finished"
    write_json(summary_path, summary)
    return 0 if all(r.get("completed") for r in arms.values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
