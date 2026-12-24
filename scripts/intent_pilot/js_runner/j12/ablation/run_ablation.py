#!/usr/bin/env python3
"""J12 matched attribution ablation: fenced ts vs same-byte plain replies.

Runs the real, untouched official Copilot 1.0.63 npm-loader.js through the
embedded Node 24.22.1 host used by ../../session/newer/pty_engine24.py, inside
a private unshare -Urn user/network namespace with only loopback and a
disposable HOME/work directory, against a synthetic Anthropic Messages
loopback provider.

Four response variants are generated for each turn (default 25 turns, 1000
generated lines):
  fenced_ts         pty_engine24 synthetic reply: ```ts + 1000 lines + ```
  plain_spaces      same reply with only backticks replaced by spaces
  long_fenced_ts    equal-byte reply with 100 long generated lines
  long_plain_spaces same long reply with backticks replaced by spaces

The default sequence runs each variant once, then repeats every variant in
reversed order (8 trials total). Each trial loads the owned opt-in diagnostic
GC probe (gc_probe.cjs) with --expose-gc --require; the probe is inert in the
loader parent and performs exactly one full GC only in the terminal
application child's exit handler after /exit, never during timed turns.
Only bounded numeric evidence, fixed identifiers and hashes are stored: no raw
reply/request contents, paths or credentials.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import sys
import threading
import time
from contextlib import contextmanager
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
JS_RUNNER = HERE.parents[1]
SESSION_NEWER = JS_RUNNER / "session" / "newer"
if str(SESSION_NEWER) not in sys.path:
    sys.path.insert(0, str(SESSION_NEWER))

import pty_engine24 as base  # noqa: E402

PROBE = (HERE / "gc_probe.cjs").resolve(strict=True)
PROBE_BASENAME = PROBE.name
NODE_OPTIONS = ["--expose-gc", "--require", str(PROBE)]
NODE_OPTIONS_REPORT = [
    "--expose-gc",
    "--require",
    f"j12/ablation/{PROBE_BASENAME}",
]
TURNS = 25
LINES = 1000
SETTLE = 0.02
ARM_LIMIT = 300.0
FULL_SEQUENCE = [
    ("fenced_ts", 1),
    ("plain_spaces", 1),
    ("long_fenced_ts", 1),
    ("long_plain_spaces", 1),
    ("long_plain_spaces", 2),
    ("long_fenced_ts", 2),
    ("plain_spaces", 2),
    ("fenced_ts", 2),
]
SMOKE_SEQUENCE = [
    ("fenced_ts", 1),
    ("plain_spaces", 1),
    ("long_fenced_ts", 1),
    ("long_plain_spaces", 1),
]
STANDARD_VARIANTS = ("fenced_ts", "plain_spaces")
LONG_VARIANTS = ("long_fenced_ts", "long_plain_spaces")
GROUPS = {
    "primary_fenced_vs_plain": STANDARD_VARIANTS,
    "long_fenced_vs_plain": LONG_VARIANTS,
}
FORBIDDEN_RESULT_PATTERNS = (
    "/tmp/",
    "/home/",
    "/applications/",
    "Bearer ",
    "HOME=",
)


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce loopback-only namespace")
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


_ORIGINAL_SYNTHETIC_REPLY = base.synthetic_reply


def long_line_count(lines: int) -> int:
    return max(1, lines // 10)


def standard_body_target_bytes(turn: int, lines: int) -> int:
    reference = _ORIGINAL_SYNTHETIC_REPLY(turn, lines)
    overhead = len("```ts\n".encode("utf-8")) + len(
        f"```\nENDREPLY{turn:04d}".encode("utf-8")
    )
    return len(reference.encode("utf-8")) - overhead


def build_long_body(turn: int, lines: int) -> tuple[str, int]:
    """Equal-byte long-line body: same total bytes as the standard body."""
    target = standard_body_target_bytes(turn, lines)
    count = long_line_count(lines)
    prefixes = [f'const long_{turn:04d}_{i:03d} = "' for i in range(count)]
    suffix = '";\n'
    minimum = sum(len(prefix.encode("utf-8")) + len(suffix) for prefix in prefixes)
    if target < minimum:
        raise ValueError("target_too_small_for_long_lines")
    extra = target - minimum
    per_line, remainder = divmod(extra, count)
    parts = []
    for index, prefix in enumerate(prefixes):
        pad = "x" * (per_line + (1 if index < remainder else 0))
        parts.append(prefix + pad + suffix)
    body = "".join(parts)
    if len(body.encode("utf-8")) != target:
        raise AssertionError("long body byte length mismatch")
    return body, count


def make_reply(variant: str, turn: int, lines: int) -> str:
    if variant == "fenced_ts":
        return _ORIGINAL_SYNTHETIC_REPLY(turn, lines)
    if variant == "plain_spaces":
        return make_reply("fenced_ts", turn, lines).replace("`", " ")
    if variant == "long_fenced_ts":
        body, _count = build_long_body(turn, lines)
        return f"```ts\n{body}```\nENDREPLY{turn:04d}"
    if variant == "long_plain_spaces":
        return make_reply("long_fenced_ts", turn, lines).replace("`", " ")
    raise ValueError(f"unknown variant: {variant}")


def reply_metrics(variant: str, turn: int, lines: int, reply: str) -> dict:
    text_lines = reply.split("\n")
    standard = variant in STANDARD_VARIANTS
    return {
        "variant": variant,
        "turn": turn,
        "reply_bytes": len(reply.encode("utf-8")),
        "newline_count": reply.count("\n"),
        "text_line_count": len(text_lines),
        "content_line_count": lines if standard else long_line_count(lines),
        "max_line_length": max((len(line) for line in text_lines), default=0),
        "backtick_count": reply.count("`"),
        "fence_line_count": sum(1 for line in text_lines if "```" in line),
        "marker_suffix_ok": reply.endswith(f"ENDREPLY{turn:04d}"),
    }


def validate_pair_relation(variant: str, turn: int, lines: int, reply: str) -> bool:
    if variant == "fenced_ts":
        plain = make_reply("plain_spaces", turn, lines)
        return (
            plain == reply.replace("`", " ")
            and len(plain.encode("utf-8")) == len(reply.encode("utf-8"))
            and plain.count("\n") == reply.count("\n")
            and "`" not in plain
        )
    if variant == "plain_spaces":
        fenced = make_reply("fenced_ts", turn, lines)
        return (
            reply == fenced.replace("`", " ")
            and len(reply.encode("utf-8")) == len(fenced.encode("utf-8"))
            and reply.count("\n") == fenced.count("\n")
            and "`" not in reply
        )
    if variant == "long_fenced_ts":
        plain = make_reply("long_plain_spaces", turn, lines)
        return (
            plain == reply.replace("`", " ")
            and len(plain.encode("utf-8")) == len(reply.encode("utf-8"))
            and plain.count("\n") == reply.count("\n")
            and "`" not in plain
        )
    if variant == "long_plain_spaces":
        fenced = make_reply("long_fenced_ts", turn, lines)
        return (
            reply == fenced.replace("`", " ")
            and len(reply.encode("utf-8")) == len(fenced.encode("utf-8"))
            and reply.count("\n") == fenced.count("\n")
            and "`" not in reply
        )
    return False


@contextmanager
def ablation_model_server(variant: str, lines: int):
    """pty_engine24 SessionModel/server with variant reply generation."""
    details: list[dict] = []
    lock = threading.Lock()
    original = base.synthetic_reply

    def generate(turn: int, line_count: int) -> str:
        reply = make_reply(variant, turn, line_count)
        metrics = reply_metrics(variant, turn, line_count, reply)
        metrics["plain_fence_relation_ok"] = validate_pair_relation(
            variant, turn, line_count, reply
        )
        with lock:
            details.append(metrics)
        return reply

    base.synthetic_reply = generate
    try:
        with base.model_server(lines) as server:
            yield server, details, lock
    finally:
        base.synthetic_reply = original


def package_fingerprint() -> dict:
    package_root = base.DEFAULT_PACKAGE
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    package_json = package_root / "package.json"
    for path in (loader, index, app, package_json):
        if not path.is_file():
            raise RuntimeError("missing_official_package_file")
    metadata = json.loads(package_json.read_text(encoding="utf-8"))
    if metadata.get("version") != base.EXPECTED_COPILOT_VERSION:
        raise RuntimeError("unexpected_copilot_version")
    hashes = {
        "loader_sha256": base.sha256_file(loader),
        "index_sha256": base.sha256_file(index),
        "app_sha256": base.sha256_file(app),
    }
    expected = {
        "loader_sha256": base.EXPECTED_LOADER_SHA256,
        "index_sha256": base.EXPECTED_INDEX_SHA256,
        "app_sha256": base.EXPECTED_APP_SHA256,
    }
    if hashes != expected:
        raise RuntimeError("official_file_hash_mismatch")
    tree_sha, file_count = base.tree_digest(package_root)
    return {
        "version": base.EXPECTED_COPILOT_VERSION,
        **hashes,
        "tree_sha256": tree_sha,
        "file_count": file_count,
    }


def engine_fingerprint() -> dict:
    engine = base.DEFAULT_ENGINE24.resolve(strict=True)
    version = base.runtime_version(engine)
    if version != base.EXPECTED_ENGINE_VERSION:
        raise RuntimeError("unexpected_embedded_node_version")
    return {
        "runtime_version": version,
        "sha256": base.sha256_file(engine),
        "entry": "original npm-loader.js",
    }


def sanitize_probe(raw: dict) -> dict:
    """Validate and keep only fixed numeric/boolean fields from the probe."""
    if not isinstance(raw, dict):
        raise ValueError("probe_not_object")
    if raw.get("schema") != 1:
        raise ValueError("probe_schema")
    for key, expected in (
        ("app_isolate", True),
        ("main_thread", True),
        ("run_app_env", True),
        ("script_basename", "index.js"),
        ("exec_basename", "ozma-js"),
    ):
        if raw.get(key) != expected:
            raise ValueError(f"probe_identity_{key}")
    if raw.get("gc_error") is not None:
        raise ValueError("probe_gc_error")
    method = raw.get("gc_method")
    if method not in ("global.gc", "v8.queryObjects"):
        raise ValueError("probe_gc_method")
    if raw.get("gc_invoked_count") != 1:
        raise ValueError("probe_gc_count")

    before_keys = (
        "used_heap_size",
        "total_heap_size",
        "total_physical_size",
        "total_available_size",
        "heap_size_limit",
        "malloced_memory",
        "peak_malloced_memory",
        "external_memory",
        "number_of_native_contexts",
        "number_of_detached_contexts",
        "rss",
        "heap_used",
        "heap_total",
        "external",
        "array_buffers",
    )

    def pick(stats):
        if not isinstance(stats, dict):
            raise ValueError("probe_stats")
        out = {}
        for key in before_keys:
            value = stats.get(key)
            if not isinstance(value, (int, float)) or isinstance(value, bool):
                raise ValueError("probe_stat_type")
            if value < 0:
                raise ValueError("probe_stat_negative")
            out[key] = int(value)
        return out

    before = pick(raw.get("before"))
    after = pick(raw.get("after"))
    elapsed = raw.get("gc_elapsed_ms")
    if not isinstance(elapsed, (int, float)) or isinstance(elapsed, bool) or elapsed < 0:
        raise ValueError("probe_elapsed")
    reclaimed = before["used_heap_size"] - after["used_heap_size"]
    return {
        "app_isolate": True,
        "main_thread": True,
        "run_app_env": True,
        "script_basename": "index.js",
        "exec_basename": "ozma-js",
        "gc_method": method,
        "gc_invoked_count": 1,
        "gc_error": None,
        "gc_elapsed_ms": round(float(elapsed), 3),
        "before": before,
        "after": after,
        "reclaimed_used_heap_bytes": reclaimed,
        "retained_used_heap_bytes": after["used_heap_size"],
        "pre_gc_used_heap_bytes": before["used_heap_size"],
        "rss_before_gc_bytes": before["rss"],
        "rss_after_gc_bytes": after["rss"],
    }


def read_probe(path: Path) -> tuple[dict | None, str | None]:
    if not path.is_file():
        return None, "probe_file_missing"
    try:
        text = path.read_text(encoding="utf-8")
    except OSError:
        return None, "probe_read_failed"
    lines = [line for line in text.splitlines() if line.strip()]
    if len(lines) != 1:
        return None, "probe_line_count_not_one"
    try:
        raw = json.loads(lines[0])
    except ValueError:
        return None, "probe_invalid_json"
    try:
        return sanitize_probe(raw), None
    except ValueError as exc:
        return None, str(exc)


def cleanup_child(child) -> None:
    if child is None:
        return
    try:
        if child.isalive():
            try:
                child.send("\x03")
                time.sleep(0.1)
                child.send("\x03")
                child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=3)
                if child.isalive():
                    child.close(force=True)
            except Exception:
                child.close(force=True)
        else:
            child.close()
    except Exception:
        try:
            child.close(force=True)
        except Exception:
            pass


def run_trial(
    trial_id: str,
    trial_index: int,
    variant: str,
    pass_number: int,
    turns: int,
    lines: int,
    settle: float,
    arm_limit: float,
    results_dir: Path,
    trial_dir: Path,
    engine: Path,
    loader: Path,
    network: dict,
) -> dict:
    output_path = trial_dir / f"{trial_id}_{variant}_pass{pass_number}.json"
    partial_path = trial_dir / f"{trial_id}_{variant}_pass{pass_number}.partial.json"
    start = time.monotonic()
    deadline = start + arm_limit
    rows: list[dict] = []
    checkpoints: list[dict] = []
    child = None
    root_ref = None
    server = None
    server_ctx = None
    details = None
    details_lock = None
    probe = None
    probe_error = "probe_not_read"
    failure = None
    timed_out = False
    eof_seen = False
    close_method = None
    close_clean = False
    exit_status = None
    signalstatus = None
    trust_prompt_seen = False
    baseline_memory = None
    workdir_empty_start = False
    timed_workload_elapsed = 0.0
    total_elapsed = 0.0
    peak_pss = 0
    peak_rss = 0
    last_pss = 0
    last_rss = 0
    gc_seen_during_turns = False
    gc_absent_before_exit = None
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
    provider_request_total = 0
    provider_response_total = 0
    extra_request_count = 0
    extra_request_turns: list[dict] = []
    marker_checks = 0
    matched_responses = 0
    request_marker_ok = True
    response_marker_ok = True
    response_lengths_ok = True
    response_lines_ok = True
    visible_marker_ok = True
    reply_relation_ok = True
    disposable_cleaned = False

    try:
        with base.disposable() as (root, home, work):
            root_ref = root
            workdir_empty_start = not any(work.iterdir())
            gc_file = root / "j12_gc_probe.json"
            server_ctx = ablation_model_server(variant, lines)
            server, details, details_lock = server_ctx.__enter__()
            endpoint = f"http://127.0.0.1:{server.server_port}"
            env = base.child_env(root, home, endpoint)
            env["OZMA_J12_GC_PROBE"] = "1"
            env["OZMA_J12_GC_FILE"] = str(gc_file)
            argv = [
                *NODE_OPTIONS,
                str(loader),
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                base.MODEL,
            ]
            try:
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
                baseline_memory = base.whole_tree_memory(proc)
                child.delaybeforesend = 0.02

                for turn in range(turns):
                    now = time.monotonic()
                    if now >= deadline:
                        timed_out = True
                        failure = "arm_deadline_before_turn"
                        break
                    remaining = deadline - now
                    request_marker = f"CTXMARK_{turn:04d}"
                    expected_marker = f"ENDREPLY{turn:04d}"
                    start_requests = len(server.history)
                    with details_lock:
                        start_details = len(details)
                    child.send(f"{request_marker} generate a sample")
                    child.send("\r")
                    try:
                        child.expect(
                            expected_marker,
                            timeout=min(90.0, max(0.2, remaining)),
                        )
                    except pexpect.TIMEOUT:
                        failure = "marker_timeout"
                        timed_out = time.monotonic() >= deadline - 0.1
                        break
                    except pexpect.EOF:
                        failure = "process_eof_before_marker"
                        break
                    if settle > 0:
                        child.expect(
                            pexpect.TIMEOUT,
                            timeout=min(
                                settle,
                                max(0.01, deadline - time.monotonic()),
                            ),
                        )
                    mem = base.whole_tree_memory(proc)
                    if gc_file.exists():
                        gc_seen_during_turns = True
                    with server.history_lock:
                        recent = list(server.history[start_requests:])
                        provider_request_total = len(server.history)
                        provider_response_total = sum(
                            1
                            for item in server.history
                            if item.get("response_generated")
                        )
                    with details_lock:
                        recent_details = list(details[start_details:])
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
                    record = candidates[-1] if candidates else {}
                    detail_candidates = [
                        item for item in recent_details if item.get("turn") == turn
                    ]
                    detail = detail_candidates[-1] if detail_candidates else {}
                    extra_records = [item for item in recent if item is not record]
                    extra_this_turn = len(extra_records)
                    extra_request_count += extra_this_turn
                    if extra_this_turn:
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
                    expected_reply = make_reply(variant, turn, lines)
                    expected_metrics = reply_metrics(
                        variant, turn, lines, expected_reply
                    )
                    request_marker_present = bool(candidates)
                    response_matched = bool(candidates) and bool(detail)
                    response_bytes = record.get("response_bytes", 0)
                    response_bytes_match = (
                        response_bytes == expected_metrics["reply_bytes"]
                    )
                    detail_metrics_ok = bool(detail) and all(
                        detail.get(key) == expected_metrics[key]
                        for key in (
                            "reply_bytes",
                            "newline_count",
                            "text_line_count",
                            "content_line_count",
                            "max_line_length",
                            "backtick_count",
                            "fence_line_count",
                            "marker_suffix_ok",
                        )
                    )
                    detail_relation_ok = detail.get("plain_fence_relation_ok") is True
                    if new_requests < 1 or extra_this_turn:
                        if failure is None:
                            failure = "unexpected_request_count"
                    if not request_marker_present:
                        request_marker_ok = False
                        if failure is None:
                            failure = "prompt_marker_missing"
                    if not response_matched:
                        response_marker_ok = False
                        if failure is None:
                            failure = "response_marker_mismatch"
                    else:
                        matched_responses += 1
                    if not response_bytes_match:
                        response_lengths_ok = False
                        if failure is None:
                            failure = "response_length_mismatch"
                    if not detail_metrics_ok or not detail_relation_ok:
                        response_lines_ok = False
                        if not detail_relation_ok:
                            reply_relation_ok = False
                        if failure is None:
                            failure = "response_line_or_pair_mismatch"
                    rows.append(
                        {
                            "turn": turn,
                            "request_marker": request_marker,
                            "request_marker_in_body": request_marker_present,
                            "new_requests": new_requests,
                            "request_bytes": record.get("request_bytes", 0),
                            "response_marker": record.get("response_marker"),
                            "response_bytes": response_bytes,
                            "expected_response_bytes": expected_metrics["reply_bytes"],
                            "response_bytes_match": response_bytes_match,
                            "response_newline_count": detail.get("newline_count"),
                            "response_text_line_count": detail.get("text_line_count"),
                            "response_content_line_count": detail.get(
                                "content_line_count"
                            ),
                            "response_max_line_length": detail.get("max_line_length"),
                            "response_fence_line_count": detail.get(
                                "fence_line_count"
                            ),
                            "response_backtick_count": detail.get("backtick_count"),
                            "response_marker_ok": response_matched,
                            "visible_marker": expected_marker,
                            "visible_ok": True,
                            "pss_kib": mem["pss_kib"],
                            "pss_anon_kib": mem["pss_anon_kib"],
                            "pss_file_kib": mem["pss_file_kib"],
                            "rss_kib": mem["rss_kib"],
                            "processes": mem["processes"],
                        }
                    )
                    marker_checks += 1
                    peak_pss = max(peak_pss, mem["pss_kib"])
                    peak_rss = max(peak_rss, mem["rss_kib"])
                    last_pss = mem["pss_kib"]
                    last_rss = mem["rss_kib"]
                    if (turn + 1) % 5 == 0 or turn + 1 == turns:
                        elapsed_now = round(time.monotonic() - start, 3)
                        checkpoints.append(
                            {
                                "turn": turn,
                                "turns_completed": turn + 1,
                                "elapsed_s": elapsed_now,
                                "pss_kib": mem["pss_kib"],
                                "rss_kib": mem["rss_kib"],
                                "last_request_bytes": record.get(
                                    "request_bytes", 0
                                ),
                            }
                        )
                        base.write_json(
                            partial_path,
                            {
                                "trial_id": trial_id,
                                "variant": variant,
                                "pass": pass_number,
                                "status": "running",
                                "turns_requested": turns,
                                "lines_per_response": lines,
                                "turns_completed": turn + 1,
                                "rows": rows,
                                "checkpoints": checkpoints,
                            },
                        )
                        print(
                            f"{trial_id} {variant} pass{pass_number}: "
                            f"turn={turn + 1}/{turns} pss_kib={mem['pss_kib']} "
                            f"elapsed_s={elapsed_now}",
                            flush=True,
                        )
                    if failure is not None:
                        break
                    if time.monotonic() >= deadline and turn + 1 < turns:
                        timed_out = True
                        failure = "arm_deadline_after_turn"
                        break

                timed_workload_elapsed = round(time.monotonic() - start, 3)
                gc_absent_before_exit = not gc_file.exists()
                if gc_seen_during_turns:
                    failure = failure or "gc_probe_written_during_turns"
                if not gc_absent_before_exit:
                    failure = failure or "gc_probe_present_before_exit"
                completed_turns = len(rows)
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
                        eof_seen
                        and exit_status == 0
                        and signalstatus is None
                        and close_method == "/exit"
                    )
                    if not close_clean and failure is None:
                        failure = "unclean_exit"
                else:
                    cleanup_child(child)
                    close_method = "ctrl_c_twice_or_forced"
                    exit_status = child.exitstatus
                    signalstatus = child.signalstatus
                    close_clean = False
                probe, probe_error = read_probe(gc_file)
                state = base.home_state(home, work)
                total_elapsed = round(time.monotonic() - start, 3)
                if gc_file.exists():
                    try:
                        gc_file.unlink()
                    except OSError:
                        pass
            finally:
                cleanup_child(child)
                if server_ctx is not None:
                    try:
                        server_ctx.__exit__(None, None, None)
                    except Exception:
                        pass
                    server_ctx = None
        disposable_cleaned = not root_ref.exists()
    except Exception as exc:
        failure = failure or f"exception_{type(exc).__name__}"
        total_elapsed = round(time.monotonic() - start, 3)
        if root_ref is not None:
            disposable_cleaned = not root_ref.exists()
        if child is not None:
            cleanup_child(child)
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass

    workload_completed = bool(
        failure is None
        and not timed_out
        and len(rows) == turns
        and marker_checks == turns
        and matched_responses == turns
        and request_marker_ok
        and response_marker_ok
        and response_lengths_ok
        and response_lines_ok
        and visible_marker_ok
        and reply_relation_ok
        and provider_request_total == turns
        and provider_response_total == turns
        and extra_request_count == 0
        and close_clean
        and close_method == "/exit"
        and exit_status == 0
        and signalstatus is None
        and gc_absent_before_exit is True
        and not gc_seen_during_turns
    )
    probe_valid = probe is not None and probe_error is None
    completed = workload_completed and probe_valid
    if failure is None and not probe_valid:
        failure = probe_error or "probe_invalid"
    if failure is None and not workload_completed:
        failure = "completion_check_failed"

    report = {
        "trial_id": trial_id,
        "trial_index": trial_index,
        "variant": variant,
        "pass": pass_number,
        "sequence_position": trial_index,
        "turns_requested": turns,
        "lines_per_response": lines,
        "settle_s": settle,
        "arm_limit_seconds": arm_limit,
        "node_options": NODE_OPTIONS_REPORT,
        "diagnostic_gc_probe": {
            "opt_in_env": "OZMA_J12_GC_PROBE=1",
            "probe": f"j12/ablation/{PROBE_BASENAME}",
            "only_at_process_exit": True,
            "file_absent_during_turns": gc_absent_before_exit,
            "gc_seen_during_turns": gc_seen_during_turns,
        },
        "completed": completed,
        "workload_completed": workload_completed,
        "probe_valid": probe_valid,
        "timed_out": timed_out,
        "failure": failure,
        "turns_completed": len(rows),
        "observed_output_markers": sum(1 for row in rows if row["visible_ok"]),
        "missing_markers": [
            f"ENDREPLY{turn:04d}"
            for turn in range(turns)
            if not any(
                row["turn"] == turn and row["visible_ok"] for row in rows
            )
        ],
        "request_markers_in_provider_bodies": request_marker_ok,
        "response_markers_in_server_responses": response_marker_ok,
        "response_lengths_ok": response_lengths_ok,
        "response_lines_ok": response_lines_ok,
        "plain_fence_relation_ok": reply_relation_ok,
        "visible_marker_checks_ok": visible_marker_ok,
        "provider_request_count": provider_request_total,
        "server_response_count": provider_response_total,
        "extra_provider_request_count": extra_request_count,
        "extra_provider_request_turns": extra_request_turns,
        "matched_completion_responses": matched_responses,
        "timed_workload_elapsed_s": timed_workload_elapsed,
        "total_elapsed_s": total_elapsed,
        "exit_phase_elapsed_s": round(
            max(0.0, total_elapsed - timed_workload_elapsed), 3
        ),
        "baseline_memory": baseline_memory,
        "sampled_peak_pss_kib": peak_pss,
        "last_turn_pss_kib": last_pss,
        "sampled_peak_rss_kib": peak_rss,
        "last_turn_rss_kib": last_rss,
        "diagnostic_gc": probe,
        "diagnostic_gc_error": probe_error,
        "close": {
            "method": close_method,
            "clean": close_clean,
            "eof_seen": eof_seen,
            "exit_status": exit_status,
            "signal": signalstatus,
        },
        "workspace": {
            "empty_at_start": workdir_empty_start,
            "session_only_folder_confirmation": trust_prompt_seen,
            "workdir_unchanged": state["workdir_unchanged"],
            "trusted_folder_persisted": state["trusted_folder_persisted"],
            "home_files_created": state["home_files_created"],
            "disposable_cleaned": disposable_cleaned,
            "compaction_events": state["compaction_events"],
            "compaction_detected": state["compaction_detected"],
        },
        "credentials": {
            "github_token_env": False,
            "provider_api_key_env": False,
            "provider_bearer_token_env": False,
        },
        "tool_grants": [],
        "network": network,
        "rows": rows,
        "checkpoints": checkpoints,
        "partial_preserved": not completed,
    }
    base.write_json(output_path, report)
    if completed:
        if partial_path.exists():
            partial_path.unlink(missing_ok=True)
    else:
        partial = dict(report)
        partial["status"] = "timed_out" if timed_out else "incomplete"
        partial["preserved_partial"] = True
        partial["rows_preserved"] = len(rows)
        partial["checkpoints_preserved"] = len(checkpoints)
        base.write_json(partial_path, partial)
    return report


def trial_summary(report: dict) -> dict:
    return {key: value for key, value in report.items() if key not in ("rows",)}


def trial_row_metrics(report: dict) -> dict:
    probe = report.get("diagnostic_gc") or {}
    return {
        "completed": report.get("completed"),
        "workload_completed": report.get("workload_completed"),
        "probe_valid": report.get("probe_valid"),
        "turns_completed": report.get("turns_completed"),
        "provider_request_count": report.get("provider_request_count"),
        "server_response_count": report.get("server_response_count"),
        "observed_output_markers": report.get("observed_output_markers"),
        "timed_workload_elapsed_s": report.get("timed_workload_elapsed_s"),
        "total_elapsed_s": report.get("total_elapsed_s"),
        "exit_phase_elapsed_s": report.get("exit_phase_elapsed_s"),
        "sampled_peak_pss_kib": report.get("sampled_peak_pss_kib"),
        "last_turn_pss_kib": report.get("last_turn_pss_kib"),
        "sampled_peak_rss_kib": report.get("sampled_peak_rss_kib"),
        "last_turn_rss_kib": report.get("last_turn_rss_kib"),
        "pre_gc_used_heap_bytes": probe.get("pre_gc_used_heap_bytes"),
        "retained_used_heap_bytes": probe.get("retained_used_heap_bytes"),
        "reclaimed_used_heap_bytes": probe.get("reclaimed_used_heap_bytes"),
        "gc_elapsed_ms": probe.get("gc_elapsed_ms"),
        "rss_before_gc_bytes": probe.get("rss_before_gc_bytes"),
        "rss_after_gc_bytes": probe.get("rss_after_gc_bytes"),
        "gc_method": probe.get("gc_method"),
        "gc_invoked_count": probe.get("gc_invoked_count"),
        "close_clean": (report.get("close") or {}).get("clean"),
        "close_method": (report.get("close") or {}).get("method"),
        "gc_file_absent_during_turns": (
            report.get("diagnostic_gc_probe") or {}
        ).get("file_absent_during_turns"),
        "trusted_folder_persisted": (
            report.get("workspace") or {}
        ).get("trusted_folder_persisted"),
        "workdir_unchanged": (report.get("workspace") or {}).get(
            "workdir_unchanged"
        ),
        "disposable_cleaned": (report.get("workspace") or {}).get(
            "disposable_cleaned"
        ),
        "failure": report.get("failure"),
    }


def metric_delta(a: dict, b: dict, key: str):
    left = a.get(key)
    right = b.get(key)
    if left is None or right is None:
        return None
    return left - right


def comparison_metrics(left: dict, right: dict, metrics: list[str]) -> dict:
    result = {}
    for key in metrics:
        delta = metric_delta(left, right, key)
        result[f"{key}_delta"] = delta
    return result


COMPARISON_METRICS = [
    "timed_workload_elapsed_s",
    "sampled_peak_pss_kib",
    "last_turn_pss_kib",
    "sampled_peak_rss_kib",
    "pre_gc_used_heap_bytes",
    "retained_used_heap_bytes",
    "reclaimed_used_heap_bytes",
    "rss_after_gc_bytes",
]


def build_group_comparison(
    trials_by_variant_pass: dict[tuple[str, int], dict],
    left_variant: str,
    right_variant: str,
    passes: list[int],
) -> dict:
    by_pass = []
    for pass_number in passes:
        left = trials_by_variant_pass.get((left_variant, pass_number))
        right = trials_by_variant_pass.get((right_variant, pass_number))
        if not left or not right:
            by_pass.append({"pass": pass_number, "available": False})
            continue
        entry = {
            "pass": pass_number,
            "available": True,
            "left_completed": left.get("completed"),
            "right_completed": right.get("completed"),
            "left_total_elapsed_s": left.get("total_elapsed_s"),
            "right_total_elapsed_s": right.get("total_elapsed_s"),
            **comparison_metrics(
                trial_row_metrics(left),
                trial_row_metrics(right),
                COMPARISON_METRICS,
            ),
        }
        by_pass.append(entry)
    direction = {}
    if all(item.get("available") for item in by_pass) and by_pass:
        for key in COMPARISON_METRICS:
            values = [item.get(f"{key}_delta") for item in by_pass]
            if any(value is None for value in values):
                direction[key] = None
            elif all(value > 0 for value in values):
                direction[key] = "positive_all_passes"
            elif all(value < 0 for value in values):
                direction[key] = "negative_all_passes"
            elif all(value == 0 for value in values):
                direction[key] = "zero_all_passes"
            else:
                direction[key] = "mixed_sign"
    return {
        "left_variant": left_variant,
        "right_variant": right_variant,
        "delta_definition": "left_variant minus right_variant",
        "passes": by_pass,
        "direction_across_passes": direction,
    }


def build_result_checks(trial_reports: list[dict], sequence: list) -> dict:
    rows_by_trial = {}
    for report in trial_reports:
        rows_by_trial[report["trial_id"]] = report.get("rows", [])
    turns = trial_reports[0]["turns_requested"] if trial_reports else 0
    bytes_per_turn: dict[int, set] = {turn: set() for turn in range(turns)}
    standard_newlines: dict[str, set] = {}
    long_newlines: dict[str, set] = {}
    for report in trial_reports:
        if not report.get("completed"):
            continue
        variant = report["variant"]
        for row in report.get("rows", []):
            bytes_per_turn.setdefault(row["turn"], set()).add(
                row.get("response_bytes")
            )
            if variant in STANDARD_VARIANTS:
                standard_newlines.setdefault(variant, set()).add(
                    row.get("response_newline_count")
                )
            if variant in LONG_VARIANTS:
                long_newlines.setdefault(variant, set()).add(
                    row.get("response_newline_count")
                )
    all_bytes_equal = bool(bytes_per_turn) and all(
        len(values) == 1 for values in bytes_per_turn.values()
    )
    standard_fenced = standard_newlines.get("fenced_ts", set())
    standard_plain = standard_newlines.get("plain_spaces", set())
    standard_lines_equal = (
        len(standard_fenced) == 1
        and len(standard_plain) == 1
        and standard_fenced == standard_plain
    )
    long_fenced = long_newlines.get("long_fenced_ts", set())
    long_plain = long_newlines.get("long_plain_spaces", set())
    long_lines_equal = (
        len(long_fenced) == 1
        and len(long_plain) == 1
        and long_fenced == long_plain
    )
    standard_expected_newlines = None
    long_expected_newlines = None
    if standard_newlines.get("fenced_ts"):
        standard_expected_newlines = next(iter(standard_newlines["fenced_ts"]))
    if long_newlines.get("long_fenced_ts"):
        long_expected_newlines = next(iter(long_newlines["long_fenced_ts"]))
    return {
        "all_trials_present": len(trial_reports) == len(sequence),
        "all_trials_completed": bool(trial_reports)
        and all(report.get("completed") for report in trial_reports),
        "all_workloads_completed": bool(trial_reports)
        and all(report.get("workload_completed") for report in trial_reports),
        "all_probes_valid": bool(trial_reports)
        and all(report.get("probe_valid") for report in trial_reports),
        "all_markers_verified": bool(trial_reports)
        and all(
            report.get("observed_output_markers") == report.get("turns_requested")
            and not report.get("missing_markers")
            and report.get("request_markers_in_provider_bodies")
            and report.get("response_markers_in_server_responses")
            for report in trial_reports
        ),
        "all_response_lengths_verified": bool(trial_reports)
        and all(report.get("response_lengths_ok") for report in trial_reports),
        "all_response_lines_verified": bool(trial_reports)
        and all(report.get("response_lines_ok") for report in trial_reports),
        "all_plain_fence_relations_verified": bool(trial_reports)
        and all(report.get("plain_fence_relation_ok") for report in trial_reports),
        "all_response_bytes_equal_per_turn_across_arms_and_repeats": all_bytes_equal,
        "primary_pair_newline_counts_equal": bool(standard_lines_equal),
        "long_pair_newline_counts_equal": bool(long_lines_equal),
        "standard_response_newline_count": standard_expected_newlines,
        "long_response_newline_count": long_expected_newlines,
        "all_clean_exit": bool(trial_reports)
        and all(
            (report.get("close") or {}).get("clean") is True
            and (report.get("close") or {}).get("method") == "/exit"
            and (report.get("close") or {}).get("exit_status") == 0
            and (report.get("close") or {}).get("signal") is None
            for report in trial_reports
        ),
        "all_gc_only_after_last_turn": bool(trial_reports)
        and all(
            report.get("diagnostic_gc_probe", {}).get("file_absent_during_turns")
            is True
            and report.get("diagnostic_gc_probe", {}).get("gc_seen_during_turns")
            is False
            and (report.get("diagnostic_gc") or {}).get("gc_invoked_count") == 1
            and (report.get("diagnostic_gc") or {}).get("app_isolate") is True
            for report in trial_reports
        ),
        "all_gc_probe_app_isolate": bool(trial_reports)
        and all(
            (report.get("diagnostic_gc") or {}).get("app_isolate") is True
            and (report.get("diagnostic_gc") or {}).get("script_basename")
            == "index.js"
            and (report.get("diagnostic_gc") or {}).get("exec_basename")
            == "ozma-js"
            and (report.get("diagnostic_gc") or {}).get("run_app_env") is True
            for report in trial_reports
        ),
        "all_workspace_clean": bool(trial_reports)
        and all(
            report.get("workspace", {}).get("workdir_unchanged") is True
            and report.get("workspace", {}).get("trusted_folder_persisted")
            is False
            and report.get("workspace", {}).get("disposable_cleaned") is True
            for report in trial_reports
        ),
        "all_network_isolated": bool(trial_reports)
        and all(
            report.get("network", {}).get("interfaces") == ["lo"]
            and report.get("network", {}).get("default_route_present") is False
            and report.get("network", {}).get("external_connect") == "denied"
            for report in trial_reports
        ),
        "no_extra_provider_requests": bool(trial_reports)
        and all(
            report.get("extra_provider_request_count") == 0
            and report.get("provider_request_count") == report.get("turns_requested")
            and report.get("server_response_count") == report.get("turns_requested")
            for report in trial_reports
        ),
    }


def build_summary(
    mode: str,
    turns: int,
    lines: int,
    sequence: list,
    trial_reports: list[dict],
    network: dict,
    package_before: dict,
    package_after: dict,
    engine: dict,
) -> dict:
    package_unchanged = package_before == package_after
    trials_by_id = {report["trial_id"]: report for report in trial_reports}
    by_variant_pass = {
        (report["variant"], report["pass"]): report for report in trial_reports
    }
    passes = sorted({report["pass"] for report in trial_reports})
    comparisons = {
        name: build_group_comparison(
            by_variant_pass, left, right, passes
        )
        for name, (left, right) in GROUPS.items()
    }
    # Equal-byte long-vs-standard comparisons for the same fenced/plain form.
    comparisons["long_fenced_vs_standard_fenced_equal_bytes"] = (
        build_group_comparison(
            by_variant_pass, "long_fenced_ts", "fenced_ts", passes
        )
    )
    comparisons["long_plain_vs_standard_plain_equal_bytes"] = (
        build_group_comparison(
            by_variant_pass, "long_plain_spaces", "plain_spaces", passes
        )
    )
    checks = build_result_checks(trial_reports, sequence)
    checks["package_and_engine_unchanged"] = package_unchanged
    checks["order_has_one_controlled_repeat_per_arm_reversed"] = (
        mode != "full"
        or sequence == FULL_SEQUENCE
    )
    all_ok = all(checks.values())
    summary = {
        "task": "J12 matched attribution ablation: fenced ts vs same-byte plain generated replies",
        "mode": mode,
        "scope": (
            "j12/ablation only; no edits elsewhere; copied logic reuses "
            "session/newer/pty_engine24.py helpers and loopback CLI path"
        ),
        "host": "embedded ozma-js Node24",
        "engine": engine,
        "package_before": package_before,
        "package_after": package_after,
        "package_unchanged": package_unchanged,
        "network": network,
        "design": {
            "turns": turns,
            "lines_per_response": lines,
            "long_line_count": long_line_count(lines),
            "variants": {
                "fenced_ts": "pty_engine24 synthetic reply with ```ts fences",
                "plain_spaces": "same reply, only backticks replaced by spaces",
                "long_fenced_ts": "equal-byte reply with long generated lines",
                "long_plain_spaces": "same long reply, backticks replaced by spaces",
            },
            "sequence": [
                {"trial_index": index, "variant": variant, "pass": pass_number}
                for index, (variant, pass_number) in enumerate(sequence)
            ],
            "node_options": NODE_OPTIONS_REPORT,
            "diagnostic_gc": (
                "one full GC only in terminal app isolate exit handler after "
                "/exit; timed workload stops at last turn; probe inert in parent"
            ),
            "prompt_tokens_env": base.MAX_PROMPT_TOKENS,
            "max_output_tokens_env": base.MAX_OUTPUT_TOKENS,
            "model": base.MODEL,
            "provider": "documented BYOK anthropic loopback",
            "package": "original untouched @github/copilot@1.0.63 npm-loader.js",
        },
        "checks": checks,
        "all_checks_ok": all_ok,
        "comparisons": comparisons,
        "trial_summaries": [trial_summary(report) for report in trial_reports],
        "arm_trials": {
            trial_id: trial_row_metrics(report)
            for trial_id, report in trials_by_id.items()
        },
        "claim_of_benefit": False,
        "attribution_conclusion": (
            "Exploratory matched single repeat per arm in reversed order. "
            "Numeric deltas are descriptive only; no production benefit is "
            "claimed for fenced formatting or for removing fences because "
            "the sample is small, shared-host exploratory and does not "
            "isolate the allocating consumer. Retained post-GC heap is "
            "distinguished from sampled PSS high water rather than inferred "
            "from RSS alone."
        ),
        "limitations": [
            "Separate J12 ablation limited to j12/ablation; sibling j12 work and all other files were not edited.",
            "Real untouched official Copilot 1.0.63 npm-loader.js (falls back to index.js) through embedded Node 24.22.1 host, using session/newer/pty_engine24.py helpers and disposable unshare -Urn loopback-only synthetic provider.",
            "Synthetic deterministic Anthropic Messages SSE replies only; no real inference, GitHub login, credentials, tools or production claim.",
            "One trial pair per pass (two trials per arm, 8 total) in reversed order on a shared host; shared-host noise and ordering can affect PSS and elapsed time, so this is exploratory rather than a statistical ranking.",
            "Sampled peak/last PSS is whole-process-tree smaps_rollup high water sampled after each turn; it includes GC debt, allocator capacity, V8 code/stack space and shared pages.",
            "The single diagnostic GC runs only in the terminal app child exit handler after /exit via --expose-gc global.gc (v8.queryObjects fallback only if needed); it is not part of the timed turn workload and does not run in the loader parent.",
            "Post-GC heap statistics describe only the app child JS isolate, not the parent loader or native/allocator/RSS high water; a single full GC is a diagnostic snapshot, not a leak proof.",
            "Timings include terminal PTY IO and startup up to the last turn sample; exit/GC phase is reported separately and excluded from timed workload comparison.",
            "Long-line variant is an equal-total-byte stress control (100 content lines vs 1000, same per-turn response bytes); marker correctness verified, but terminal wrap/rendering behavior differs from the primary workload.",
            "No raw reply contents, request bodies, file paths or credentials are stored; only bounded numeric evidence, fixed names and hashes.",
        ],
    }
    return summary


def check_no_forbidden_patterns(data: dict) -> list[str]:
    text = json.dumps(data, sort_keys=True)
    return [
        pattern for pattern in FORBIDDEN_RESULT_PATTERNS if pattern in text
    ]


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--turns", type=int, default=None)
    parser.add_argument("--lines", type=int, default=LINES)
    parser.add_argument("--settle", type=float, default=SETTLE)
    parser.add_argument("--arm-limit", type=float, default=ARM_LIMIT)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)

    network = base.enforce_network_policy()
    package_before = package_fingerprint()
    engine = base.DEFAULT_ENGINE24.resolve(strict=True)
    loader = base.DEFAULT_PACKAGE / "npm-loader.js"
    engine_info = engine_fingerprint()
    if not PROBE.is_file():
        raise SystemExit("missing owned GC probe")

    mode = "smoke" if args.smoke else "full"
    turns = args.turns if args.turns is not None else (2 if args.smoke else TURNS)
    if turns < 1 or args.lines < 1:
        parser.error("turns and lines must be positive")
    sequence = SMOKE_SEQUENCE if args.smoke else FULL_SEQUENCE
    results_dir = args.results_dir
    trial_dir = results_dir / ("smoke_trials" if args.smoke else "trials")
    results_dir.mkdir(parents=True, exist_ok=True)
    trial_dir.mkdir(parents=True, exist_ok=True)

    trial_reports = []
    for index, (variant, pass_number) in enumerate(sequence, start=1):
        trial_id = f"t{index:02d}"
        print(
            f"start {trial_id} variant={variant} pass={pass_number} "
            f"turns={turns} lines={args.lines}",
            flush=True,
        )
        report = run_trial(
            trial_id,
            index,
            variant,
            pass_number,
            turns,
            args.lines,
            args.settle,
            args.arm_limit,
            results_dir,
            trial_dir,
            engine,
            loader,
            network,
        )
        trial_reports.append(report)
        summary_line = trial_row_metrics(report)
        print(
            f"done {trial_id} variant={variant} pass={pass_number} "
            f"completed={report['completed']} failure={report['failure']} "
            f"turns={report['turns_completed']}/{turns} "
            f"peak_pss_kib={report['sampled_peak_pss_kib']} "
            f"last_pss_kib={report['last_turn_pss_kib']} "
            f"timed_s={report['timed_workload_elapsed_s']} "
            f"retained_heap={summary_line['retained_used_heap_bytes']} "
            f"gc_invoked={summary_line['gc_invoked_count']}",
            flush=True,
        )

    package_after = package_fingerprint()
    summary = build_summary(
        mode,
        turns,
        args.lines,
        sequence,
        trial_reports,
        network,
        package_before,
        package_after,
        engine_info,
    )
    forbidden = check_no_forbidden_patterns(summary)
    summary["forbidden_pattern_scan"] = {
        "clean": not forbidden,
        "patterns_checked": len(FORBIDDEN_RESULT_PATTERNS),
        "hit_count": len(forbidden),
    }
    if forbidden:
        summary["all_checks_ok"] = False
    summary_name = "smoke_summary.json" if args.smoke else "ablation_summary.json"
    output = results_dir / summary_name
    base.write_json(output, summary)
    print(
        f"summary={summary_name} checks_ok={summary['all_checks_ok']} "
        f"trials={len(trial_reports)} forbidden_clean={not forbidden}",
        flush=True,
    )
    return 0 if summary["all_checks_ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
