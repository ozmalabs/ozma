#!/usr/bin/env python3
"""Multi-turn interactive PTY check for Copilot 1.0.63 BYOK under ozma-js.

Runs unchanged official index.js inside a private user/network namespace with
only loopback, a disposable empty work directory and a disposable HOME, using
documented account-free BYOK environment variables only. A synthetic Anthropic
Messages-format loopback model replies to each turn with 1000 generated lines
and a visible ENDREPLY marker. Folder trust is confirmed session-only with the
default 'Yes' choice; no tools are granted, no credentials are set.

Supports a 3-turn smoke test and sequential 650-turn default and
--optimize-for-size arms, each capped at 18 minutes, with incremental
checkpoints and compact sanitized reports.
"""

from __future__ import annotations

import argparse
import errno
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
JS_RUNNER = HERE.parent.parent
DEFAULT_OZMA = JS_RUNNER / "host/target/release/ozma-js"
DEFAULT_PACKAGE = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
DEFAULT_ENTRY = DEFAULT_PACKAGE / "index.js"
MODEL = "claude-sonnet-4.6"
LINES_DEFAULT = 1000
ARM_LIMIT_DEFAULT = 18 * 60
SMOKE_TURNS = 3
LONG_TURNS = 650
ROW_FIELDS = [
    "turn",
    "marker",
    "visible",
    "new_requests",
    "request_total",
    "request_bytes",
    "prompt_marker_in_request",
    "pss_kib",
    "pss_anon_kib",
    "pss_file_kib",
    "rss_kib",
    "processes",
]
LIMITS = [
    "No credentials, GitHub login/token, provider API key/bearer token or ambient user state were used.",
    "No tool grants or allow-all flags were passed; folder confirmation was session-only 'Yes' in an empty disposable directory and synthetic replies contain text only.",
    "Each 650-turn arm is capped at 18 minutes; an incomplete or timed-out arm is reported with its completed turn count and is not claimed as completed.",
    "Whole-tree memory samples cover the ozma-js loader and its child process tree as observed after each turn.",
    "The synthetic model is deterministic, loopback-only and Anthropic Messages-format; no real inference or performance benchmark claim follows.",
    "Network denial applies only to the probe's private user/network namespace.",
    "Results apply to this pinned Linux x86-64 setup and are separate from preview pins.",
]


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
    root = Path(tempfile.mkdtemp(prefix="ozma-pty-", dir=base))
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
        "COPILOT_PROVIDER_MAX_PROMPT_TOKENS": "100000000",
        "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS": "32000",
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
        last_match = None
        for match in re.finditer(rb"CTXMARK_(\d{4})", body):
            last_match = match
        turn = int(last_match.group(1)) if last_match else None
        record = {
            "path": self.path,
            "bytes": length,
            "prompt_markers": body.count(b"CTXMARK_"),
            "last_turn": turn,
            "stream_requested": b'"stream":true' in body,
        }
        with self.server.history_lock:
            self.server.history.append(record)
        reply = (
            synthetic_reply(turn, self.server.lines)
            if turn is not None
            else self.server.fallback_reply
        )
        tokens = max(1, len(body) // 4)
        model = MODEL
        usage = {
            "input_tokens": tokens,
            "output_tokens": max(2, len(reply) // 4),
        }
        answer = {
            "id": "msg_" + str(len(self.server.history)),
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [{"type": "text", "text": reply}],
            "stop_reason": "end_turn",
            "stop_sequence": None,
            "usage": usage,
        }
        try:
            if "count_tokens" in self.path:
                data = json.dumps({"input_tokens": tokens}).encode()
                kind = "application/json"
            elif record["stream_requested"]:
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
                        "delta": {
                            "stop_reason": "end_turn",
                            "stop_sequence": None,
                        },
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
    totals = {"processes": 0, "pss_kib": 0, "pss_anon_kib": 0, "pss_file_kib": 0, "rss_kib": 0}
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
        trusted = bool(
            config.get("trustedFolders") or config.get("trusted_folders")
        )
    return {
        "home_files_created": len(files),
        "trusted_folder_persisted": trusted,
        "workdir_unchanged": not any(work.iterdir()),
        **compaction_observation(home),
    }


def compaction_observation(home: Path) -> dict:
    """Count real compaction/truncation events and warnings in disposable state."""
    event_types: list[str] = []
    event_total = 0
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
                    if isinstance(kind, str) and (
                        "compact" in kind.lower() or "truncat" in kind.lower()
                    ):
                        event_types.append(kind)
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
        "compaction_detected": compaction_events > 0 or log_compaction_warnings > 0,
        "compaction_log_non_threshold_lines": log_compaction_performed,
        "compaction_log_lines_total": log_compaction_lines,
        "session_event_lines_scanned": event_total,
    }


def slug_for(arm: str) -> str:
    return "default" if arm == "default" else "optimize_for_size"


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(path)


def arm_summary(report: dict, include_rows: bool = True) -> dict:
    summary = {k: v for k, v in report.items() if k != "rows"}
    if include_rows:
        summary["rows"] = report.get("rows", [])
    else:
        summary["row_count"] = len(report.get("rows", []))
    return summary


def run_arm(
    arm: str,
    turns: int,
    lines: int,
    settle: float,
    arm_limit: float,
    checkpoint_every: int,
    results_dir: Path,
    output_path: Path | None,
    ozma: Path,
    entry: Path,
    network: dict,
) -> dict:
    slug = slug_for(arm)
    if output_path is None:
        output_path = results_dir / f"pty_{slug}.json"
    partial_path = output_path.with_name(f"pty_{slug}.partial.json")
    node_options = ["--optimize-for-size"] if arm == "optimize-for-size" else []
    start = time.monotonic()
    deadline = start + arm_limit
    rows: list[list] = []
    checkpoints: list[dict] = []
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
    elapsed = 0.0
    workdir_empty_start = False
    state = {
        "home_files_created": 0,
        "trusted_folder_persisted": False,
        "workdir_unchanged": False,
    }
    marker_checks = 0
    missing_markers: list[str] = []
    request_ok = True
    prompt_marker_ok = True
    unexpected_requests = 0
    peak_pss = 0
    peak_rss = 0
    last_pss = 0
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
                str(entry),
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                MODEL,
            ]
            child = pexpect.spawn(
                str(ozma),
                argv,
                env=env,
                cwd=str(work),
                dimensions=(40, 120),
                maxread=65536,
                timeout=30,
            )
            proc = psutil.Process(child.pid)
            # Wait for the real folder-trust dialog and accept default item 1
            # ("Yes"), which grants session-only trust in this empty directory.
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
                marker = f"ENDREPLY{turn:04d}"
                prompt = f"CTXMARK_{turn:04d} generate a sample"
                start_requests = len(server.history)
                child.send(prompt)
                child.send("\r")
                try:
                    child.expect(
                        marker,
                        timeout=min(60.0, max(0.2, remaining)),
                    )
                except pexpect.TIMEOUT:
                    arm_error = "marker_timeout"
                    missing_markers.append(marker)
                    if time.monotonic() >= deadline - 0.1:
                        timed_out = True
                    break
                except pexpect.EOF:
                    arm_error = "process_eof_before_marker"
                    missing_markers.append(marker)
                    break
                marker_checks += 1
                if settle > 0:
                    child.expect(pexpect.TIMEOUT, timeout=min(settle, max(0.01, deadline - time.monotonic())))
                mem = whole_tree_memory(proc)
                with server.history_lock:
                    recent = list(server.history[start_requests:])
                    total_requests = len(server.history)
                new_requests = len(recent)
                request_bytes = recent[0]["bytes"] if recent else 0
                request = recent[0] if recent else {}
                prompt_marker_in_request = bool(
                    request and request.get("last_turn") == turn
                )
                if new_requests != 1:
                    request_ok = False
                    arm_error = "unexpected_request_count"
                if len(recent) != 1 or not prompt_marker_in_request:
                    if new_requests == 1:
                        arm_error = "prompt_marker_missing"
                unexpected_requests += max(0, new_requests - 1)
                if not prompt_marker_in_request:
                    prompt_marker_ok = False
                rows.append(
                    [
                        turn,
                        marker,
                        True,
                        new_requests,
                        total_requests,
                        request_bytes,
                        prompt_marker_in_request,
                        mem["pss_kib"],
                        mem["pss_anon_kib"],
                        mem["pss_file_kib"],
                        mem["rss_kib"],
                        mem["processes"],
                    ]
                )
                peak_pss = max(peak_pss, mem["pss_kib"])
                peak_rss = max(peak_rss, mem["rss_kib"])
                last_pss = mem["pss_kib"]
                elapsed = round(time.monotonic() - start, 3)
                if (turn + 1) % checkpoint_every == 0 or turn + 1 == turns:
                    checkpoint = {
                        "turn": turn,
                        "turns_completed": turn + 1,
                        "request_total": total_requests,
                        "elapsed_s": elapsed,
                        "pss_kib": mem["pss_kib"],
                        "rss_kib": mem["rss_kib"],
                        "processes": mem["processes"],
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
                            "last_marker": marker,
                            "request_count_observed": total_requests,
                            "rows": rows,
                            "checkpoints": checkpoints,
                        },
                    )
                    print(
                        f"{arm}: turn={turn + 1}/{turns} requests={total_requests} "
                        f"pss_kib={mem['pss_kib']} rss_kib={mem['rss_kib']} "
                        f"elapsed_s={elapsed}",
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
                # Close cleanly via the documented /exit command.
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
                    eof_seen
                    and exit_status == 0
                    and signalstatus is None
                )
                if not close_clean and arm_error is None:
                    arm_error = "unclean_exit"
            else:
                # Incomplete arm: attempt a short clean exit, otherwise force close.
                if child.isalive():
                    try:
                        child.send("\x03")
                        time.sleep(0.1)
                        child.send("\x03")
                        child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=3)
                        if child.isalive():
                            child.close(force=True)
                        else:
                            child.close()
                        close_method = "ctrl_c_twice"
                    except Exception:
                        child.close(force=True)
                        close_method = "forced"
                exit_status = child.exitstatus
                signalstatus = child.signalstatus
                close_clean = (
                    exit_status == 0 and signalstatus is None and close_method == "ctrl_c_twice"
                )
            elapsed = round(time.monotonic() - start, 3)
            with server.history_lock:
                total_requests = len(server.history)
            if total_requests != turns:
                request_ok = False
            state = home_state(home, work)
            disposable_cleaned = False
        disposable_cleaned = not root_ref.exists() if root_ref else False
        completed = (
            arm_error is None
            and not timed_out
            and len(rows) == turns
            and marker_checks == turns
            and close_clean
            and request_ok
            and prompt_marker_ok
            and total_requests == turns
        )
        last_marker = rows[-1][1] if rows else None
        compaction_detected = bool(state.get("compaction_detected"))
        report = {
            "arm": arm,
            "slug": slug,
            "host": "embedded ozma-js",
            "entry": "official index.js",
            "copilot_version": "1.0.63",
            "node_options": node_options,
            "model": MODEL,
            "provider": "documented BYOK anthropic loopback",
            "turns_requested": turns,
            "lines_per_response": lines,
            "settle_s": settle,
            "arm_limit_seconds": arm_limit,
            "completed": completed,
            "timed_out": timed_out,
            "failure": arm_error,
            "turns_completed": len(rows),
            "visible_markers_checked": marker_checks,
            "observed_output_markers": marker_checks,
            "all_visible_markers_seen": marker_checks == turns,
            "missing_markers": missing_markers,
            "missing_marker_count": len(missing_markers),
            "missing_markers_after_compaction": (
                missing_markers if compaction_detected else []
            ),
            "request_count_expected": turns,
            "request_count_observed": total_requests,
            "request_count_ok": request_ok and total_requests == turns,
            "all_turns_one_request": request_ok and unexpected_requests == 0,
            "unexpected_requests": unexpected_requests,
            "all_prompt_markers_in_requests": prompt_marker_ok,
            "first_marker": rows[0][1] if rows else None,
            "last_marker": last_marker,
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
                "detected": compaction_detected,
                "events": state.get("compaction_events", 0),
                "event_types": state.get("compaction_event_types", []),
                "log_non_threshold_lines": state.get(
                    "compaction_log_non_threshold_lines", 0
                ),
                "log_lines_total": state.get("compaction_log_lines_total", 0),
                "session_event_lines_scanned": state.get(
                    "session_event_lines_scanned", 0
                ),
            },
            "counts_distinct": {
                "provider_request_count": total_requests,
                "observed_output_marker_count": marker_checks,
                "expected_provider_request_count": turns,
                "expected_output_marker_count": turns,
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
            "provider_limits_env": {
                "max_prompt_tokens": 100000000,
                "max_output_tokens": 32000,
            },
            "network": network,
            "row_fields": ROW_FIELDS,
            "rows": rows,
            "checkpoints": checkpoints,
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
            "compaction_detected": False,
            "compaction_log_non_threshold_lines": 0,
            "compaction_log_lines_total": 0,
            "session_event_lines_scanned": 0,
        }
        compaction_detected = False
        disposable_cleaned = root_ref is None or not root_ref.exists()
        total_requests = len(server.history) if server is not None else 0
        report = {
            "arm": arm,
            "slug": slug,
            "host": "embedded ozma-js",
            "entry": "official index.js",
            "copilot_version": "1.0.63",
            "node_options": node_options,
            "model": MODEL,
            "provider": "documented BYOK anthropic loopback",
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
            "all_visible_markers_seen": marker_checks == turns,
            "missing_markers": missing_markers,
            "missing_marker_count": len(missing_markers),
            "missing_markers_after_compaction": (
                missing_markers if compaction_detected else []
            ),
            "request_count_expected": turns,
            "request_count_observed": total_requests,
            "request_count_ok": False,
            "all_turns_one_request": False,
            "unexpected_requests": unexpected_requests,
            "all_prompt_markers_in_requests": prompt_marker_ok,
            "first_marker": rows[0][1] if rows else None,
            "last_marker": rows[-1][1] if rows else None,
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
                "detected": compaction_detected,
                "events": state.get("compaction_events", 0),
                "event_types": state.get("compaction_event_types", []),
                "log_non_threshold_lines": state.get(
                    "compaction_log_non_threshold_lines", 0
                ),
                "log_lines_total": state.get("compaction_log_lines_total", 0),
                "session_event_lines_scanned": state.get(
                    "session_event_lines_scanned", 0
                ),
            },
            "counts_distinct": {
                "provider_request_count": total_requests,
                "observed_output_marker_count": marker_checks,
                "expected_provider_request_count": turns,
                "expected_output_marker_count": turns,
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
            "provider_limits_env": {
                "max_prompt_tokens": 100000000,
                "max_output_tokens": 32000,
            },
            "network": network,
            "row_fields": ROW_FIELDS,
            "rows": rows,
            "checkpoints": checkpoints,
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
        # Preserve the incremental partial alongside the final incomplete report.
        if partial_path.exists():
            partial = json.loads(partial_path.read_text())
            partial["status"] = "timed_out" if report.get("timed_out") else "incomplete"
            partial["failure"] = report.get("failure")
            partial["turns_completed"] = report.get("turns_completed")
            partial["elapsed_s"] = report.get("elapsed_s")
            partial["last_marker"] = report.get("last_marker")
            partial["request_count_observed"] = report.get("request_count_observed")
            partial["observed_output_markers"] = report.get("observed_output_markers")
            partial["missing_markers"] = report.get("missing_markers", [])
            write_json(partial_path, partial)
        else:
            write_json(partial_path, report)
    return report


def combined_report(
    smoke: dict | None,
    arms: dict[str, dict],
    status: str,
    network: dict,
) -> dict:
    return {
        "research": "Copilot 1.0.63 unchanged index.js interactive PTY BYOK multi-turn",
        "status": status,
        "sequential_order": ["default", "optimize-for-size"],
        "smoke": arm_summary(smoke, include_rows=True) if smoke else None,
        "arms": {
            arm: arm_summary(report, include_rows=False)
            for arm, report in arms.items()
        },
        "all_requested_arms_completed": bool(arms)
        and all(report.get("completed") for report in arms.values()),
        "network": network,
        "limits": LIMITS,
    }


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ozma-js", type=Path, default=DEFAULT_OZMA)
    parser.add_argument("--entry", type=Path, default=DEFAULT_ENTRY)
    parser.add_argument(
        "--results-dir", type=Path, default=HERE / "results"
    )
    parser.add_argument("--arm-limit", type=float, default=ARM_LIMIT_DEFAULT)
    parser.add_argument("--lines", type=int, default=LINES_DEFAULT)
    parser.add_argument("--settle", type=float, default=0.02)
    parser.add_argument("--checkpoint-every", type=int, default=25)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--smoke-only", action="store_true")
    parser.add_argument(
        "--arm", choices=["default", "optimize-for-size"], default=None
    )
    parser.add_argument("--turns", type=int, default=None)
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    network = enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    ozma = args.ozma_js.resolve(strict=True)
    entry = args.entry.resolve(strict=True)
    if not entry.is_file():
        raise SystemExit("official index.js entry missing")
    args.results_dir.mkdir(parents=True, exist_ok=True)
    smoke_path = args.results_dir / "pty_smoke.json"
    combined_path = args.results_dir / "pty_turns.json"
    if args.smoke_only:
        report = run_arm(
            "default",
            SMOKE_TURNS,
            args.lines,
            args.settle,
            args.arm_limit,
            args.checkpoint_every,
            args.results_dir,
            args.output or smoke_path,
            ozma,
            entry,
            network,
        )
        return 0 if report.get("completed") else 1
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
            ozma,
            entry,
            network,
        )
        return 0 if report.get("completed") else 1
    # Default --all orchestration: 3-turn smoke, then sequential 650-turn arms.
    smoke = run_arm(
        "default",
        SMOKE_TURNS,
        args.lines,
        args.settle,
        args.arm_limit,
        args.checkpoint_every,
        args.results_dir,
        smoke_path,
        ozma,
        entry,
        network,
    )
    write_json(
        combined_path,
        combined_report(smoke, {}, "smoke_passed_running_arms" if smoke.get("completed") else "smoke_failed", network),
    )
    print(
        f"smoke completed={smoke['completed']} turns={smoke['turns_completed']} "
        f"requests={smoke['request_count_observed']} elapsed_s={smoke['elapsed_s']}",
        flush=True,
    )
    if not smoke.get("completed"):
        return 1
    arms: dict[str, dict] = {}
    for arm in ("default", "optimize-for-size"):
        report = run_arm(
            arm,
            LONG_TURNS,
            args.lines,
            args.settle,
            args.arm_limit,
            args.checkpoint_every,
            args.results_dir,
            args.results_dir / f"pty_{slug_for(arm)}.json",
            ozma,
            entry,
            network,
        )
        arms[arm] = report
        status = "complete" if report.get("completed") else (
            "timed_out" if report.get("timed_out") else "incomplete"
        )
        write_json(
            combined_path,
            combined_report(smoke, arms, status, network),
        )
        print(
            f"arm={arm} completed={report['completed']} timed_out={report['timed_out']} "
            f"turns_completed={report['turns_completed']}/{report['turns_requested']} "
            f"requests={report['request_count_observed']} elapsed_s={report['elapsed_s']}",
            flush=True,
        )
    write_json(
        combined_path,
        combined_report(smoke, arms, "finished", network),
    )
    return 0 if all(report.get("completed") for report in arms.values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
