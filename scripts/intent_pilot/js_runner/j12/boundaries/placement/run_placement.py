#!/usr/bin/env python3
"""J12 boundaries placement experiment harness (CW-only under placement/).

Runs the official Copilot 1.0.63 npm-loader.js through the embedded Node 24
`ozma-js` host in a private loopback-only `unshare -Urn` namespace, with a
disposable HOME/work directory and synthetic synthetic-loopback Messages
provider. No account, credential, ambient environment or tool grant is used.

Only the placement preload is opt-in and app-child-only. Modes:

  count-only   Runs the real application child PTY with the placement preload
               in count-only mode (no addon loaded/called). Shows gate counts
               and observations on the actual synthetic workload.
  native       Requires `--addon /absolute/path`; runs the application child
               PTY with the placement preload in native mode. Missing or
               unloadable addon fails closed in the preload and is reported
               as native_ready=false; the addon path is never inspected,
               hashed, waited for, or written into reports.
  control      Runs the same synthetic PTY workload without any preload.
  pair         Runs paired control vs native arms (default 25 turns x 1000
               lines) and reports marker parity, memory/timing observations
               and raw descriptive deltas. It does not assume or deploy any
               benefit; native remains opt-in only.

All generated report files contain counts, booleans, sizes, hashes and timing
numbers only: no application content, arguments, receiver data, addon paths or
synthetic response code is persisted.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import statistics
import sys
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.dont_write_bytecode = True

import pexpect  # noqa: E402
import psutil  # noqa: E402

HERE = Path(__file__).resolve().parent
NEWER = (HERE.parents[2] / "session" / "newer").resolve()
sys.path.insert(0, str(NEWER))
import pty_engine24 as base  # noqa: E402

PRELOAD = (HERE / "placement_preload.cjs").resolve()
DEFAULT_ENGINE = Path(
    "/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js"
)
DEFAULT_PACKAGE = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot"
)
MODEL = base.MODEL
DEFAULT_TURNS = 25
DEFAULT_LINES = 1000
DEFAULT_SETTLE = 0.02
DEFAULT_ARM_LIMIT = 900.0
DEFAULT_CHECKPOINT_EVERY = 5
ROW_FIELDS = [
    "turn",
    "request_marker_present",
    "new_requests",
    "request_bytes",
    "response_marker_matched",
    "response_bytes",
    "server_response_count",
    "visible_marker_ok",
    "visible_ok",
    "pss_kib",
    "pss_anon_kib",
    "pss_file_kib",
    "pss_shmem_kib",
    "rss_kib",
    "sealed_memfd_mapped_bytes",
    "sealed_memfd_uncharged_bytes",
    "adjusted_total_bytes",
    "processes",
]
LIMITS = [
    "Separate J12 placement experiment only under the placement directory; sibling and upstream application/runtime files were not edited or replaced.",
    "Native substitution is opt-in and app-child-only; preload gates require explicit fixture-only environment and mode, and no default deployment is performed.",
    "No credentials, GitHub login/token, provider API key/bearer token, ambient environment, real prompts or tool grants were used.",
    "Folder confirmation is session-only in a disposable empty directory; synthetic provider responses contain generated text only and no tools are exercised.",
    "Loopback-only network policy applies only to this probe's private user/network namespace.",
    "Timing and memory deltas are raw descriptive samples from single or few pairs on the same host; no benefit, production performance, residency or update compatibility is assumed.",
    "The native strings addon is supplied by absolute CLI argument when ready; this harness does not inspect, hash or wait for it, and fails closed if it cannot be loaded.",
    "adjusted_total_bytes is pss_kib*1024 plus mapped sealed-memfd bytes from proc maps minus pss_shmem_kib*1024 already charged in PSS; it is a sampled accounting metric, not a production residency proof.",
]
FORBIDDEN_PATTERNS = [
    r"/[A-Za-z0-9_.-]+/",
    r"Bearer\s",
    r"HOME=",
    r"const record_",
    r"```ts",
    r"ENDREPLY",
    r"CTXMARK_",
    r"generate a sample",
    r"strings\.node",
]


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


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_name(path.name + ".tmp")
    temp.write_text(
        json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    temp.replace(path)


def check_sanitized(obj: object) -> list[str]:
    text = obj if isinstance(obj, str) else json.dumps(obj, sort_keys=True)
    errors = []
    for pattern in FORBIDDEN_PATTERNS:
        if re.search(pattern, text):
            errors.append(f"forbidden_pattern:{pattern}")
    return errors


def read_process_memory(pid: int) -> dict:
    sample = {
        "pss_kib": 0,
        "pss_anon_kib": 0,
        "pss_file_kib": 0,
        "pss_shmem_kib": 0,
        "rss_kib": 0,
        "sealed_memfd_mapped_bytes": 0,
        "sealed_memfd_mapping_count": 0,
        "read_ok": False,
    }
    try:
        text = Path(f"/proc/{pid}/smaps_rollup").read_text()
    except OSError:
        text = ""
    if text:
        values = {}
        for line in text.splitlines()[1:]:
            if ":" not in line:
                continue
            key, rest = line.split(":", 1)
            parts = rest.split()
            if parts and parts[0].isdigit():
                values[key] = int(parts[0])
        if values:
            sample["pss_kib"] = values.get("Pss", 0)
            sample["pss_anon_kib"] = values.get("Pss_Anon", 0)
            sample["pss_file_kib"] = values.get("Pss_File", 0)
            sample["pss_shmem_kib"] = values.get("Pss_Shmem", 0)
            sample["rss_kib"] = values.get("Rss", 0)
            sample["read_ok"] = True
    try:
        maps = Path(f"/proc/{pid}/maps").read_text()
    except OSError:
        maps = ""
    sealed_bytes = 0
    sealed_count = 0
    for line in maps.splitlines():
        if "memfd:" not in line or "ozma-j12-strings" not in line:
            continue
        parts = line.split()
        if not parts or "-" not in parts[0]:
            continue
        try:
            start_hex, end_hex = parts[0].split("-", 1)
            start = int(start_hex, 16)
            end = int(end_hex, 16)
            if end > start:
                sealed_bytes += end - start
                sealed_count += 1
        except ValueError:
            continue
    sample["sealed_memfd_mapped_bytes"] = sealed_bytes
    sample["sealed_memfd_mapping_count"] = sealed_count
    return sample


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
        "pss_shmem_kib": 0,
        "rss_kib": 0,
        "sealed_memfd_mapped_bytes": 0,
        "sealed_memfd_mapping_count": 0,
    }
    for proc in procs:
        sample = read_process_memory(proc.pid)
        if not sample["read_ok"]:
            continue
        totals["processes"] += 1
        totals["pss_kib"] += sample["pss_kib"]
        totals["pss_anon_kib"] += sample["pss_anon_kib"]
        totals["pss_file_kib"] += sample["pss_file_kib"]
        totals["pss_shmem_kib"] += sample["pss_shmem_kib"]
        totals["rss_kib"] += sample["rss_kib"]
        totals["sealed_memfd_mapped_bytes"] += sample[
            "sealed_memfd_mapped_bytes"
        ]
        totals["sealed_memfd_mapping_count"] += sample[
            "sealed_memfd_mapping_count"
        ]
    pss_shmem_bytes = totals["pss_shmem_kib"] * 1024
    mapped_bytes = totals["sealed_memfd_mapped_bytes"]
    totals["pss_shmem_bytes"] = pss_shmem_bytes
    totals["sealed_memfd_uncharged_bytes"] = max(
        0, mapped_bytes - pss_shmem_bytes
    )
    totals["adjusted_total_bytes"] = (
        totals["pss_kib"] * 1024 + mapped_bytes - pss_shmem_bytes
    )
    return totals


def placement_reply(turn: int, lines: int) -> str:
    """Owned synthetic identity fixture: code marker plus ANSI formatting."""
    body = "".join(
        f'\x1b[32mconst record_{turn}_{j} = {{name:"sample", count:{j * 13}}};\x1b[0m\n'
        for j in range(lines)
    )
    return f"```ts\n{body}```\nENDREPLY{turn:04d}"


class PlacementSessionModel(BaseHTTPRequestHandler):
    """Streaming Anthropic Messages loopback fixture owned by this harness."""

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
            placement_reply(turn, self.server.lines)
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
        record = {
            "path": self.path,
            "request_bytes": length,
            "request_markers_in_body": len(markers),
            "request_marker": request_marker,
            "request_marker_in_body": request_marker_in_body,
            "last_turn": turn,
            "stream_requested": stream_requested,
            "response_marker": response_marker,
            "response_bytes": len(reply),
            "response_generated": True,
            "status": 200,
        }
        with self.server.history_lock:
            self.server.history.append(record)
        try:
            if "count_tokens" in self.path:
                data = json.dumps(
                    {"input_tokens": usage["input_tokens"]}
                ).encode()
                kind = "application/json"
            elif stream_requested:
                events = [
                    {
                        "type": "message_start",
                        "message": {
                            **answer,
                            "content": [],
                            "stop_reason": None,
                        },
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
                    "event: "
                    + item["type"]
                    + "\ndata: "
                    + json.dumps(item)
                    + "\n\n"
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
def placement_model_server(lines: int):
    server = ThreadingHTTPServer(("127.0.0.1", 0), PlacementSessionModel)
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


def run_arm(
    kind: str,
    turns: int,
    lines: int,
    settle: float,
    arm_limit: float,
    checkpoint_every: int,
    engine: Path,
    package_root: Path,
    network: dict,
    preload_path: Path,
    preload_sha: str,
    addon_path: str | None,
) -> dict:
    loader = package_root / "npm-loader.js"
    start = time.monotonic()
    deadline = start + arm_limit
    rows: list[list] = []
    missing_markers: int = 0
    extra_request_count = 0
    extra_request_turns: list[dict] = []
    matched_responses = 0
    marker_checks = 0
    peak_pss = 0
    peak_pss_shmem = 0
    peak_sealed_memfd_mapped_bytes = 0
    peak_adjusted_total_bytes = 0
    peak_rss = 0
    last_pss = 0
    last_pss_shmem = 0
    last_sealed_memfd_mapped_bytes = 0
    last_adjusted_total_bytes = 0
    request_bytes_points: list[tuple[int, int]] = []
    baseline_memory = None
    error: str | None = None
    timed_out = False
    eof_seen = False
    close_method = None
    close_clean = False
    exit_status = None
    signalstatus = None
    trust_prompt_seen = False
    workdir_empty_start = False
    state: dict = {}
    preload_report = None
    preload_errors: list[str] = []
    preload_present = False
    root_ref = None
    child = None
    total_requests = 0
    total_responses = 0
    elapsed = 0.0

    try:
        with base.disposable() as (root, home, work):
            root_ref = root
            workdir_empty_start = not any(work.iterdir())
            with placement_model_server(lines) as server:
                endpoint = f"http://127.0.0.1:{server.server_port}"
                env = base.child_env(root, home, endpoint)
                preload_report_path = root / "j12_placement_preload.json"
                node_options: list[str] = []
                if kind != "control":
                    env["OZMA_J12_PLACEMENT"] = "1"
                    env["OZMA_J12_PLACEMENT_FIXTURE_ONLY"] = "1"
                    env["OZMA_J12_PLACEMENT_MODE"] = (
                        "count-only" if kind == "count-only" else "native"
                    )
                    env["OZMA_J12_PLACEMENT_OUT"] = str(preload_report_path)
                    if kind == "native":
                        if addon_path is None or not os.path.isabs(addon_path):
                            raise RuntimeError("addon_path_not_absolute")
                        env["OZMA_J12_PLACEMENT_ADDON"] = addon_path
                    node_options = ["--require", str(preload_path)]
                argv = [
                    *node_options,
                    str(loader),
                    "--disable-builtin-mcps",
                    "--no-auto-update",
                    "--model",
                    MODEL,
                ]
                print(
                    f"arm={kind} launching turns={turns} lines={lines}",
                    flush=True,
                )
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
                child.delaybeforesend = 0.02
                for turn in range(turns):
                    now = time.monotonic()
                    if now >= deadline:
                        timed_out = True
                        error = "arm_deadline_before_turn"
                        missing_markers += 1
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
                        error = "marker_timeout"
                        timed_out = time.monotonic() >= deadline - 0.1
                        missing_markers += 1
                        break
                    except pexpect.EOF:
                        error = "process_eof_before_marker"
                        missing_markers += 1
                        break
                    if settle > 0:
                        child.expect(
                            pexpect.TIMEOUT,
                            timeout=min(
                                settle, max(0.01, deadline - time.monotonic())
                            ),
                        )
                    mem = whole_tree_memory(proc)
                    with server.history_lock:
                        recent = list(server.history[start_requests:])
                        total_requests = len(server.history)
                        total_responses = sum(
                            1
                            for item in server.history
                            if item.get("response_generated")
                        )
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
                    response_matched = bool(candidates)
                    extra_records = [
                        item for item in recent if item is not record
                    ]
                    extra_this_turn = len(extra_records)
                    extra_request_count += extra_this_turn
                    if extra_this_turn > 0:
                        extra_request_turns.append(
                            {
                                "turn": turn,
                                "extra_count": extra_this_turn,
                                "request_bytes": [
                                    item.get("request_bytes")
                                    for item in extra_records
                                ],
                                "response_bytes": [
                                    item.get("response_bytes")
                                    for item in extra_records
                                ],
                            }
                        )
                    if not operation_marker_ok(
                        request_marker_present, response_matched
                    ) and error is None:
                        error = "marker_mismatch"
                    if not response_matched:
                        missing_markers += 1
                    else:
                        matched_responses += 1
                    request_bytes = int(
                        record.get("request_bytes", 0) or 0
                    )
                    response_bytes = int(
                        record.get("response_bytes", 0) or 0
                    )
                    if request_marker_present:
                        request_bytes_points.append((turn, request_bytes))
                    rows.append(
                        [
                            turn,
                            request_marker_present,
                            len(recent),
                            request_bytes,
                            response_matched,
                            response_bytes,
                            total_responses,
                            True,
                            True,
                            mem["pss_kib"],
                            mem["pss_anon_kib"],
                            mem["pss_file_kib"],
                            mem["pss_shmem_kib"],
                            mem["rss_kib"],
                            mem["sealed_memfd_mapped_bytes"],
                            mem["sealed_memfd_uncharged_bytes"],
                            mem["adjusted_total_bytes"],
                            mem["processes"],
                        ]
                    )
                    marker_checks += 1
                    peak_pss = max(peak_pss, mem["pss_kib"])
                    peak_pss_shmem = max(
                        peak_pss_shmem, mem["pss_shmem_kib"]
                    )
                    peak_sealed_memfd_mapped_bytes = max(
                        peak_sealed_memfd_mapped_bytes,
                        mem["sealed_memfd_mapped_bytes"],
                    )
                    peak_adjusted_total_bytes = max(
                        peak_adjusted_total_bytes,
                        mem["adjusted_total_bytes"],
                    )
                    peak_rss = max(peak_rss, mem["rss_kib"])
                    last_pss = mem["pss_kib"]
                    last_pss_shmem = mem["pss_shmem_kib"]
                    last_sealed_memfd_mapped_bytes = mem[
                        "sealed_memfd_mapped_bytes"
                    ]
                    last_adjusted_total_bytes = mem["adjusted_total_bytes"]
                    elapsed = round(time.monotonic() - start, 3)
                    if (
                        (turn + 1) % checkpoint_every == 0
                        or turn + 1 == turns
                    ):
                        print(
                            f"arm={kind} turn={turn + 1}/{turns} "
                            f"requests={total_requests} "
                            f"responses={total_responses} "
                            f"request_bytes={request_bytes} "
                            f"pss_kib={mem['pss_kib']} "
                            f"elapsed_s={elapsed}",
                            flush=True,
                        )
                    if error is not None:
                        break
                    if time.monotonic() >= deadline and turn + 1 < turns:
                        timed_out = True
                        error = "arm_deadline_after_turn"
                        missing_markers += turns - (turn + 1)
                        break

                completed_turns = len(rows)
                if error is None and completed_turns == turns:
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
                        eof_seen
                        and exit_status == 0
                        and signalstatus is None
                    )
                    if not close_clean and error is None:
                        error = "unclean_exit"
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
                elapsed = round(time.monotonic() - start, 3)
                with server.history_lock:
                    total_requests = len(server.history)
                    total_responses = sum(
                        1
                        for item in server.history
                        if item.get("response_generated")
                    )
                state = base.home_state(home, work)
                if kind != "control":
                    preload_present = preload_report_path.is_file()
                    if preload_present:
                        try:
                            preload_report = json.loads(
                                preload_report_path.read_text(
                                    encoding="utf-8"
                                )
                            )
                            preload_errors = check_sanitized(preload_report)
                        except (OSError, ValueError):
                            preload_report = None
                            preload_errors = ["preload_report_unreadable"]
                    else:
                        preload_errors = ["preload_report_missing"]
                    if preload_report is None and error is None:
                        error = "preload_report_missing"
                    if preload_errors and error is None:
                        error = "preload_report_unsanitized"
        disposable_cleaned = not root_ref.exists() if root_ref else False
    except Exception as exc:
        error = f"exception_{type(exc).__name__}"
        elapsed = round(time.monotonic() - start, 3)
        if child is not None:
            try:
                close_method = "forced"
                if child.isalive():
                    child.close(force=True)
                exit_status = child.exitstatus
                signalstatus = child.signalstatus
            except Exception:
                pass
        disposable_cleaned = root_ref is None or not root_ref.exists()

    missing = [turn for turn in range(turns) if turn >= len(rows)]
    request_count_ok = len(rows) == turns and all(
        row[1] is True and row[2] >= 1 for row in rows
    )
    response_count_ok = matched_responses == turns
    marker_ok = marker_checks == turns and not missing
    bytes_change = base.request_bytes_change(request_bytes_points)
    compaction_detected = bool(state.get("compaction_detected"))
    compaction_observed = bool(
        compaction_detected
        or not bytes_change["request_bytes_monotonic_non_decreasing"]
    )
    if (
        extra_request_count
        and not compaction_observed
        and error is None
    ):
        error = "unexpected_extra_requests_without_compaction"

    native_ready = True
    if kind == "native":
        addon_info = (
            preload_report.get("addon", {}) if preload_report else {}
        )
        native_ready = bool(
            preload_report is not None
            and preload_report.get("mode") == "native"
            and addon_info.get("loaded") is True
            and addon_info.get("has_from_string") is True
            and addon_info.get("has_global_stats") is True
            and isinstance(addon_info.get("global_stats_before"), dict)
            and isinstance(addon_info.get("global_stats_after"), dict)
        )
    elif kind == "count-only":
        native_ready = bool(
            preload_report is not None
            and preload_report.get("mode") == "count-only"
        )

    completed = (
        error is None
        and not timed_out
        and len(rows) == turns
        and marker_checks == turns
        and close_clean
        and request_count_ok
        and response_count_ok
        and marker_ok
        and total_requests == turns
        and total_responses == turns
        and matched_responses == turns
        and not preload_errors
        and (kind == "control" or preload_present)
    )
    return {
        "arm": kind,
        "mode": kind,
        "completed": completed,
        "timed_out": timed_out,
        "failure": error,
        "turns_requested": turns,
        "turns_completed": len(rows),
        "lines_per_response": lines,
        "settle_s": settle,
        "arm_limit_seconds": arm_limit,
        "missing_marker_count": len(missing)
        + sum(1 for row in rows if not row[4]),
        "visible_markers_checked": marker_checks,
        "counts": {
            "expected_turn_completion_request_count": turns,
            "provider_request_count": total_requests,
            "expected_server_response_count": turns,
            "server_response_count": total_responses,
            "extra_provider_request_count": extra_request_count,
            "matched_completion_response_count": matched_responses,
            "request_count_ok": request_count_ok,
            "response_count_ok": response_count_ok,
            "output_marker_count_ok": marker_ok,
        },
        "extra_provider_request_turns": extra_request_turns,
        "rows": rows,
        "row_fields": ROW_FIELDS,
        "elapsed_s": elapsed,
        "peak_pss_kib": peak_pss,
        "last_turn_pss_kib": last_pss,
        "peak_rss_kib": peak_rss,
        "peak_pss_shmem_kib": peak_pss_shmem,
        "last_turn_pss_shmem_kib": last_pss_shmem,
        "peak_sealed_memfd_mapped_bytes": peak_sealed_memfd_mapped_bytes,
        "last_turn_sealed_memfd_mapped_bytes": (
            last_sealed_memfd_mapped_bytes
        ),
        "peak_adjusted_total_bytes": peak_adjusted_total_bytes,
        "last_turn_adjusted_total_bytes": last_adjusted_total_bytes,
        "memory_note": "adjusted_total_bytes = pss_kib*1024 + sealed_memfd_mapped_bytes - pss_shmem_kib*1024",
        "baseline_memory": baseline_memory,
        "close": {
            "method": close_method,
            "clean": close_clean,
            "eof_seen": eof_seen,
            "exit_status": exit_status,
            "signal": signalstatus,
        },
        "compaction": {
            "max_prompt_tokens_env": base.MAX_PROMPT_TOKENS,
            "detected_events": compaction_detected,
            "observed": compaction_observed,
            "events": state.get("compaction_events", 0),
            "event_types": state.get("compaction_event_types", []),
            "event_counts": state.get("compaction_event_counts", {}),
            **bytes_change,
        },
        "workspace": {
            "empty_at_start": workdir_empty_start,
            "session_only_folder_confirmation": trust_prompt_seen,
            "workdir_unchanged": state.get("workdir_unchanged"),
            "trusted_folder_persisted": state.get(
                "trusted_folder_persisted"
            ),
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
        "preload": {
            "enabled": kind != "control",
            "expected_mode": (
                None
                if kind == "control"
                else "count-only" if kind == "count-only" else "native"
            ),
            "file_sha256": None if kind == "control" else preload_sha,
            "report": preload_report,
            "report_sanitization_errors": preload_errors,
        },
        "native_ready": native_ready,
    }


def operation_marker_ok(request_present: bool, response_matched: bool) -> bool:
    return bool(request_present and response_matched)


def compare_marker_parity(
    control: dict, native: dict, turns: int
) -> dict:
    control_rows = control.get("rows", [])
    native_rows = native.get("rows", [])
    mismatch_turns: list[int] = []
    if len(control_rows) == len(native_rows):
        for index in range(len(control_rows)):
            c = control_rows[index]
            n = native_rows[index]
            # Compare completion/marker and bytes fields, not memory samples.
            same = (
                c[0] == n[0]
                and all(c[i] == n[i] for i in range(1, 9))
            )
            if not same:
                mismatch_turns.append(index)
    c_counts = control.get("counts", {})
    n_counts = native.get("counts", {})
    checks = {
        "both_completed": bool(
            control.get("completed") and native.get("completed")
        ),
        "turns_equal": control.get("turns_completed")
        == native.get("turns_completed")
        == turns,
        "provider_requests_equal": c_counts.get(
            "provider_request_count"
        )
        == n_counts.get("provider_request_count"),
        "server_responses_equal": c_counts.get("server_response_count")
        == n_counts.get("server_response_count"),
        "matched_completion_responses_equal": c_counts.get(
            "matched_completion_response_count"
        )
        == n_counts.get("matched_completion_response_count"),
        "extra_requests_equal": c_counts.get(
            "extra_provider_request_count"
        )
        == n_counts.get("extra_provider_request_count"),
        "rows_equal_on_markers_and_bytes": len(control_rows)
        == len(native_rows)
        == turns
        and not mismatch_turns,
    }
    return {
        "ok": all(checks.values()),
        "checks": checks,
        "mismatch_turns": mismatch_turns,
    }


def delta_between(control: dict, native: dict) -> dict:
    return {
        "elapsed_s_delta_native_minus_control": round(
            (native.get("elapsed_s") or 0.0)
            - (control.get("elapsed_s") or 0.0),
            3,
        ),
        "peak_pss_kib_delta_native_minus_control": (
            native.get("peak_pss_kib") or 0
        )
        - (control.get("peak_pss_kib") or 0),
        "last_turn_pss_kib_delta_native_minus_control": (
            native.get("last_turn_pss_kib") or 0
        )
        - (control.get("last_turn_pss_kib") or 0),
        "peak_rss_kib_delta_native_minus_control": (
            native.get("peak_rss_kib") or 0
        )
        - (control.get("peak_rss_kib") or 0),
        "peak_pss_shmem_kib_delta_native_minus_control": (
            native.get("peak_pss_shmem_kib") or 0
        )
        - (control.get("peak_pss_shmem_kib") or 0),
        "peak_sealed_memfd_mapped_bytes_delta_native_minus_control": (
            native.get("peak_sealed_memfd_mapped_bytes") or 0
        )
        - (control.get("peak_sealed_memfd_mapped_bytes") or 0),
        "peak_adjusted_total_bytes_delta_native_minus_control": (
            native.get("peak_adjusted_total_bytes") or 0
        )
        - (control.get("peak_adjusted_total_bytes") or 0),
        "last_turn_adjusted_total_bytes_delta_native_minus_control": (
            native.get("last_turn_adjusted_total_bytes") or 0
        )
        - (control.get("last_turn_adjusted_total_bytes") or 0),
    }


def summarize_observations(report: dict | None) -> dict | None:
    if not report:
        return None
    stats = report.get("stats", {})
    addon = report.get("addon", {})
    delta = addon.get("global_stats_delta") or {}
    fields = [
        "observed_join_calls",
        "eligible_outputs",
        "addon_attempts",
        "returned_equal",
        "misses",
        "addon_errors",
        "addon_unavailable",
        "reentrant_skipped",
        "postprocess_errors",
        "native_backed_confirmed",
        "capacity_fallbacks_confirmed",
        "error_fallbacks_confirmed",
        "empty_fallbacks_confirmed",
        "unclassified_addon_calls",
    ]
    out = {field: stats.get(field, 0) for field in fields}
    out.update(
        {
            "addon_loaded": addon.get("loaded"),
            "has_from_string": addon.get("has_from_string"),
            "has_global_stats": addon.get("has_global_stats"),
            "global_stats_delta": delta,
            "global_stats_after": addon.get("global_stats_after"),
            "addon_attempts_match_global_calls": (
                stats.get("addon_attempts") == delta.get("from_string_calls")
                if delta
                else False
            ),
            "native_backed_match_global_external": (
                stats.get("native_backed_confirmed")
                == delta.get("from_string_external")
                if delta
                else False
            ),
            "capacity_fallbacks_match_global_capacity": (
                stats.get("capacity_fallbacks_confirmed")
                == delta.get("from_string_fallbacks_capacity")
                if delta
                else False
            ),
        }
    )
    return out


def aggregate_observations(reports: list[dict | None]) -> dict | None:
    summaries = [summarize_observations(item) for item in reports]
    summaries = [item for item in summaries if item is not None]
    if not summaries:
        return None
    sum_fields = [
        "observed_join_calls",
        "eligible_outputs",
        "addon_attempts",
        "returned_equal",
        "misses",
        "addon_errors",
        "addon_unavailable",
        "reentrant_skipped",
        "postprocess_errors",
        "native_backed_confirmed",
        "capacity_fallbacks_confirmed",
        "error_fallbacks_confirmed",
        "empty_fallbacks_confirmed",
        "unclassified_addon_calls",
    ]
    global_keys = [
        "from_string_calls",
        "from_string_external",
        "from_string_fallbacks_capacity",
        "from_string_fallbacks_error",
        "from_string_empty",
        "from_string_copied_bytes",
        "total_backings",
        "unmapped_backings",
        "sealed_copy_bytes",
        "live_backings",
        "live_external",
        "mapped_bytes",
    ]
    aggregated = {
        field: sum(item.get(field, 0) or 0 for item in summaries)
        for field in sum_fields
    }
    delta_sum = {}
    for key in global_keys:
        delta_sum[key] = sum(
            (item.get("global_stats_delta") or {}).get(key, 0) or 0
            for item in summaries
        )
    aggregated.update(
        {
            "addon_loaded_all": all(
                item.get("addon_loaded") is True for item in summaries
            ),
            "has_from_string_all": all(
                item.get("has_from_string") is True for item in summaries
            ),
            "has_global_stats_all": all(
                item.get("has_global_stats") is True for item in summaries
            ),
            "global_stats_delta": delta_sum,
            "addon_attempts_match_global_calls_all": all(
                item.get("addon_attempts_match_global_calls")
                for item in summaries
            ),
            "native_backed_match_global_external_all": all(
                item.get("native_backed_match_global_external")
                for item in summaries
            ),
            "capacity_fallbacks_match_global_capacity_all": all(
                item.get("capacity_fallbacks_match_global_capacity")
                for item in summaries
            ),
        }
    )
    return aggregated


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--preload", type=Path, default=PRELOAD)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument(
        "--mode",
        choices=("pair", "count-only", "native", "control"),
        default="pair",
    )
    parser.add_argument("--addon", default=None)
    parser.add_argument("--turns", type=int, default=DEFAULT_TURNS)
    parser.add_argument("--lines", type=int, default=DEFAULT_LINES)
    parser.add_argument("--pairs", type=int, default=1)
    parser.add_argument(
        "--order",
        choices=("alternate", "control-first", "native-first"),
        default="alternate",
    )
    parser.add_argument("--settle", type=float, default=DEFAULT_SETTLE)
    parser.add_argument("--arm-limit", type=float, default=DEFAULT_ARM_LIMIT)
    parser.add_argument(
        "--checkpoint-every",
        type=int,
        default=DEFAULT_CHECKPOINT_EVERY,
    )
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument(
        "--in-netns", action="store_true", help=argparse.SUPPRESS
    )
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    network = base.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    if args.pairs < 1:
        parser.error("--pairs must be >= 1")
    if args.turns < 1 or args.lines < 1:
        parser.error("--turns and --lines must be >= 1")
    addon_arg = args.addon
    if args.mode in ("pair", "native"):
        if addon_arg is None:
            parser.error("--addon absolute path is required for this mode")
        if not os.path.isabs(addon_arg):
            parser.error("--addon must be an absolute path")
    else:
        addon_arg = None

    preload_path = args.preload.resolve(strict=True)
    preload_sha = sha256_file(preload_path)
    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    for required in (loader, index, app, package_root / "package.json"):
        if not required.is_file():
            raise SystemExit(f"missing expected official file: {required.name}")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != base.EXPECTED_COPILOT_VERSION:
        raise SystemExit("official package version is not 1.0.63")
    before = {}
    for name, path, expected in (
        ("loader", loader, base.EXPECTED_LOADER_SHA256),
        ("index", index, base.EXPECTED_INDEX_SHA256),
        ("app", app, base.EXPECTED_APP_SHA256),
    ):
        digest = sha256_file(path)
        if digest != expected:
            raise SystemExit(f"official file hash mismatch: {name}")
        before[name] = digest
    tree_before, tree_count = base.tree_digest(package_root)
    engine_version = base.runtime_version(engine)
    if engine_version != base.EXPECTED_ENGINE_VERSION:
        raise SystemExit(f"unexpected embedded Node version: {engine_version}")
    if args.output is None:
        args.results_dir.mkdir(parents=True, exist_ok=True)
        filename = (
            "placement_pair.json"
            if args.mode == "pair"
            else f"placement_{args.mode}.json"
        )
        output = (args.results_dir / filename).resolve()
    else:
        output = args.output.resolve()
        output.parent.mkdir(parents=True, exist_ok=True)

    engine_sha_before = sha256_file(engine)
    package_meta = {
        "version": base.EXPECTED_COPILOT_VERSION,
        "commit": package_json.get("buildMetadata", {}).get("gitCommit"),
        "loader_sha256": before["loader"],
        "index_sha256": before["index"],
        "app_sha256": before["app"],
        "tree_sha256_before": tree_before,
        "file_count": tree_count,
    }
    engine_meta = {
        "runtime_version": engine_version,
        "sha256": engine_sha_before,
        "entry": "original npm-loader.js (Node24 fallback to official index.js)",
    }
    preload_meta = {
        "file_sha256": preload_sha,
        "fixture_only_gate_required": True,
        "app_child_only": True,
        "opt_in": True,
    }

    if args.mode == "pair":
        pairs = []
        for pair_index in range(args.pairs):
            if args.order == "alternate":
                order = (
                    ("control", "native")
                    if pair_index % 2 == 0
                    else ("native", "control")
                )
            elif args.order == "control-first":
                order = ("control", "native")
            else:
                order = ("native", "control")
            arm_reports = {}
            for kind in order:
                arm_reports[kind] = run_arm(
                    kind,
                    args.turns,
                    args.lines,
                    args.settle,
                    args.arm_limit,
                    args.checkpoint_every,
                    engine,
                    package_root,
                    network,
                    preload_path,
                    preload_sha,
                    addon_arg,
                )
            parity = compare_marker_parity(
                arm_reports["control"],
                arm_reports["native"],
                args.turns,
            )
            deltas = delta_between(
                arm_reports["control"], arm_reports["native"]
            )
            native_obs = (
                arm_reports["native"].get("preload", {}).get("report")
            )
            pairs.append(
                {
                    "pair_index": pair_index,
                    "arm_order": list(order),
                    "control": arm_reports["control"],
                    "native": arm_reports["native"],
                    "marker_parity": parity,
                    "descriptive_native_minus_control": deltas,
                    "native_observations": native_obs,
                    "native_ready": arm_reports["native"].get(
                        "native_ready"
                    ),
                }
            )
        after = {
            "loader": sha256_file(loader),
            "index": sha256_file(index),
            "app": sha256_file(app),
        }
        tree_after, tree_count_after = base.tree_digest(package_root)
        engine_sha_after = sha256_file(engine)
        untouched = (
            after == before
            and tree_after == tree_before
            and tree_count_after == tree_count
            and engine_sha_after == engine_sha_before
        )
        all_pairs_valid = all(
            pair["control"]["completed"]
            and pair["native"]["completed"]
            and pair["marker_parity"]["ok"]
            and pair["native_ready"] is True
            for pair in pairs
        )
        parity_all = all(pair["marker_parity"]["ok"] for pair in pairs)
        native_ready_all = all(
            pair["native_ready"] is True for pair in pairs
        )
        deltas_list = [
            pair["descriptive_native_minus_control"] for pair in pairs
        ]
        if args.pairs == 1:
            summary_deltas = deltas_list[0]
        else:
            summary_deltas = {
                "median_" + key: statistics.median(
                    [item[key] for item in deltas_list]
                )
                for key in deltas_list[0]
            }
        observation_summary = aggregate_observations(
            [pair.get("native_observations") for pair in pairs]
        )
        report = {
            "research": "J12 boundaries placement paired control vs native Array.join post-result substitution",
            "mode": "pair",
            "turns_requested": args.turns,
            "lines_per_response": args.lines,
            "pairs_requested": args.pairs,
            "addon_argument_absolute": True,
            "package": {
                **package_meta,
                "tree_sha256_after": tree_after,
            },
            "engine": engine_meta,
            "preload": preload_meta,
            "network": network,
            "pairs": pairs,
            "summary": {
                "all_pairs_valid": all_pairs_valid,
                "marker_parity_all": parity_all,
                "native_ready_all": native_ready_all,
                "descriptive_deltas": summary_deltas,
                "native_observations_summary": observation_summary,
                "descriptive_note": "raw single/few-pair descriptive samples only; no benefit or residency claim; native substitution remains opt-in and is not deployed by default",
            },
            "inputs_unchanged": untouched,
            "limits": LIMITS,
        }
        checks = []
        if not all_pairs_valid:
            checks.append("pair validity/marker parity/native readiness not satisfied")
        if not untouched:
            checks.append("inputs changed")
        sanitizer_errors = check_sanitized(report)
        if sanitizer_errors:
            checks.extend(sanitizer_errors)
        report["completion_checks"] = {"ok": not checks, "errors": checks}
        report["status"] = "finished" if not checks else "incomplete"
        write_json(output, report)
        print(
            f"mode=pair pairs={args.pairs} turns={args.turns} "
            f"all_pairs_valid={all_pairs_valid} "
            f"marker_parity_all={parity_all} "
            f"native_ready_all={native_ready_all} "
            f"inputs_unchanged={untouched} ok={not checks}",
            flush=True,
        )
        print(
            "summary "
            + json.dumps(
                {
                    "descriptive_deltas": summary_deltas,
                    "native_observations_summary": observation_summary,
                    "note": "descriptive only; no benefit assumed; opt-in not deployed",
                },
                sort_keys=True,
            ),
            flush=True,
        )
        return 0 if not checks else 1

    arm = run_arm(
        args.mode,
        args.turns,
        args.lines,
        args.settle,
        args.arm_limit,
        args.checkpoint_every,
        engine,
        package_root,
        network,
        preload_path,
        preload_sha,
        addon_arg,
    )
    after = {
        "loader": sha256_file(loader),
        "index": sha256_file(index),
        "app": sha256_file(app),
    }
    tree_after, tree_count_after = base.tree_digest(package_root)
    engine_sha_after = sha256_file(engine)
    untouched = (
        after == before
        and tree_after == tree_before
        and tree_count_after == tree_count
        and engine_sha_after == engine_sha_before
    )
    checks = []
    if not arm.get("completed"):
        checks.append("arm not completed")
    if not untouched:
        checks.append("inputs changed")
    if args.mode == "native" and arm.get("native_ready") is not True:
        checks.append("native addon not ready/loaded")
    if args.mode == "count-only" and arm.get("native_ready") is not True:
        checks.append("count-only preload report missing")
    observations = arm.get("preload", {}).get("report")
    report = {
        "research": "J12 boundaries placement diagnostic post-result Array.join substitution",
        "mode": args.mode,
        "turns_requested": args.turns,
        "lines_per_response": args.lines,
        "addon_argument_absolute": args.mode == "native",
        "package": {
            **package_meta,
            "tree_sha256_after": tree_after,
        },
        "engine": engine_meta,
        "preload": preload_meta,
        "network": network,
        "arm": arm,
        "observations": observations,
        "observations_summary": summarize_observations(observations),
        "inputs_unchanged": untouched,
        "limits": LIMITS,
    }
    sanitizer_errors = check_sanitized(report)
    if sanitizer_errors:
        checks.extend(sanitizer_errors)
    report["completion_checks"] = {"ok": not checks, "errors": checks}
    report["status"] = "finished" if not checks else "incomplete"
    write_json(output, report)
    run_counts = arm.get("counts", {})
    print(
        f"mode={args.mode} completed={arm.get('completed')} "
        f"turns={arm.get('turns_completed')}/{args.turns} "
        f"requests={run_counts.get('provider_request_count')} "
        f"responses={run_counts.get('server_response_count')} "
        f"elapsed_s={arm.get('elapsed_s')} "
        f"peak_pss_kib={arm.get('peak_pss_kib')} "
        f"native_ready={arm.get('native_ready')} "
        f"inputs_unchanged={untouched} ok={not checks}",
        flush=True,
    )
    if observations:
        print(
            "observations "
            + json.dumps(
                {
                    "mode": observations.get("mode"),
                    "addon": observations.get("addon"),
                    "stats": observations.get("stats"),
                },
                sort_keys=True,
            ),
            flush=True,
        )
    return 0 if not checks else 1


if __name__ == "__main__":
    raise SystemExit(main())
