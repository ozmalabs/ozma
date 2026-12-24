#!/usr/bin/env python3
"""J12 policy experiment: V8 intermediate memory policies on embedded Node 24.

Uses the unchanged actual embedded Node 24 ozma-js host and the unchanged
official Copilot 1.0.63 npm-loader.js in the loopback-only environment from
../../session/newer/pty_engine24.py. This file only adds policy candidates,
preflight flag/inheritance checks, adjacent screening pairs, frozen criteria
verification and paired reversed-order 100-turn runs. It does not force a full
GC, does not modify prompts/compaction/saved sessions, and makes no native
ownership or live-release claim.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
SIBLING_NEWER = HERE.parent.parent / "session" / "newer"
sys.path.insert(0, str(SIBLING_NEWER))
import pty_engine24 as base  # noqa: E402

MAX_PROMPT_TOKENS = base.MAX_PROMPT_TOKENS
MODEL = base.MODEL
ROW_FIELDS = base.ROW_FIELDS
V8_FLAG_NAMES = (
    "--optimize-for-size",
    "--heap-growing-percent",
    "--max-semi-space-size",
    "--min-semi-space-size",
    "--semi-space-growth-factor",
    "--max-old-space-size",
)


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


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def load_criteria(path: Path) -> tuple[dict, str, bytes]:
    raw = path.read_bytes()
    criteria = json.loads(raw.decode("utf-8"))
    if criteria.get("schema") != "ozma-j12-policy-criteria-v1":
        raise SystemExit("unexpected criteria schema")
    return criteria, sha256_bytes(raw), raw


def verify_frozen(criteria_sha: str, raw: bytes, results_dir: Path) -> dict:
    freeze_path = results_dir / "criteria_freeze.json"
    copied_path = results_dir / "criteria.json"
    if not freeze_path.is_file() or not copied_path.is_file():
        raise SystemExit("criteria not frozen: run --mode freeze first")
    freeze = json.loads(freeze_path.read_text())
    if freeze.get("criteria_sha256") != criteria_sha:
        raise SystemExit("criteria hash differs from frozen hash")
    if sha256_bytes(copied_path.read_bytes()) != criteria_sha:
        raise SystemExit("frozen criteria copy hash mismatch")
    if sha256_bytes(raw) != criteria_sha:
        raise SystemExit("criteria source hash mismatch")
    return freeze


def freeze_criteria(criteria_path: Path, results_dir: Path) -> dict:
    criteria, criteria_sha, raw = load_criteria(criteria_path)
    freeze_path = results_dir / "criteria_freeze.json"
    copied_path = results_dir / "criteria.json"
    if freeze_path.exists():
        existing = json.loads(freeze_path.read_text())
        if existing.get("criteria_sha256") != criteria_sha:
            raise SystemExit("criteria already frozen with a different hash")
        return existing
    copied_path.write_bytes(raw)
    freeze = {
        "schema": criteria["schema"],
        "criteria_sha256": criteria_sha,
        "criteria_bytes": len(raw),
        "frozen_utc": criteria.get("frozen_utc"),
        "frozen_before_any_arm": True,
        "copy": "results/criteria.json",
    }
    base.write_json(freeze_path, freeze)
    return freeze


def read_loadavg() -> dict:
    try:
        parts = Path("/proc/loadavg").read_text().split()
        return {
            "load1": round(float(parts[0]), 2),
            "load5": round(float(parts[1]), 2),
            "load15": round(float(parts[2]), 2),
            "runnable_over_total": parts[3],
            "cpu_count": os.cpu_count(),
        }
    except (OSError, ValueError, IndexError):
        return {
            "load1": None,
            "load5": None,
            "load15": None,
            "runnable_over_total": None,
            "cpu_count": os.cpu_count(),
        }


def forbidden_gc_flags(node_options: list[str], criteria: dict) -> list[str]:
    forbidden = criteria["constraints"]["forbidden_node_options_substrings"]
    found = []
    for option in node_options:
        low = option.lower()
        for item in forbidden:
            if item.lower() in low:
                found.append(option)
                break
    return found


def validate_environment(engine: Path, package_root: Path) -> dict:
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    for path in (loader, index, app, package_root / "package.json"):
        if not path.is_file():
            raise SystemExit(f"missing expected official file: {path.name}")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != base.EXPECTED_COPILOT_VERSION:
        raise SystemExit("official package version is not 1.0.63")
    expected = {
        "loader": (loader, base.EXPECTED_LOADER_SHA256),
        "index": (index, base.EXPECTED_INDEX_SHA256),
        "app": (app, base.EXPECTED_APP_SHA256),
    }
    hashes = {}
    for name, (path, expected_hash) in expected.items():
        digest = base.sha256_file(path)
        if digest != expected_hash:
            raise SystemExit(f"official file hash mismatch: {name}")
        hashes[name] = digest
    tree_before, tree_count = base.tree_digest(package_root)
    engine_version = base.runtime_version(engine)
    if engine_version != base.EXPECTED_ENGINE_VERSION:
        raise SystemExit(f"unexpected embedded Node version: {engine_version}")
    return {
        "loader": loader,
        "index": index,
        "app": app,
        "hashes": hashes,
        "tree_before": tree_before,
        "tree_count": tree_count,
        "engine_version": engine_version,
        "engine_sha256": base.sha256_file(engine),
    }


def package_after(engine: Path, package_root: Path, env_info: dict) -> dict:
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    after_hashes = {
        "loader": base.sha256_file(loader),
        "index": base.sha256_file(index),
        "app": base.sha256_file(app),
    }
    tree_after, tree_count_after = base.tree_digest(package_root)
    engine_after = base.sha256_file(engine)
    unchanged = (
        after_hashes == env_info["hashes"]
        and tree_after == env_info["tree_before"]
        and tree_count_after == env_info["tree_count"]
        and engine_after == env_info["engine_sha256"]
    )
    return {
        "version": base.EXPECTED_COPILOT_VERSION,
        "loader_sha256": env_info["hashes"]["loader"],
        "index_sha256": env_info["hashes"]["index"],
        "app_sha256": env_info["hashes"]["app"],
        "tree_sha256": env_info["tree_before"],
        "tree_sha256_after": tree_after,
        "file_count": env_info["tree_count"],
        "unchanged": unchanged,
        "engine": {
            "runtime_version": env_info["engine_version"],
            "sha256": env_info["engine_sha256"],
            "unchanged": engine_after == env_info["engine_sha256"],
            "entry": "original npm-loader.js",
        },
    }


def process_evidence(proc: psutil.Process, node_options: list[str]) -> dict:
    try:
        procs = [proc, *proc.children(recursive=True)]
    except psutil.Error:
        procs = [proc]
    entries = []
    for pr in procs:
        try:
            cmd = pr.cmdline()
            exe_name = Path(pr.exe()).name
        except (psutil.Error, OSError):
            continue
        script = None
        for arg in cmd[1:]:
            if arg.startswith("-"):
                continue
            name = Path(arg).name
            if name.endswith((".js", ".cjs", ".mjs")):
                script = name
                break
        present = [opt for opt in node_options if opt in cmd]
        entries.append(
            {
                "exe_basename": exe_name,
                "script_basename": script,
                "node_options_present": present,
                "all_expected_options_present": present == list(node_options),
            }
        )
    loader_entries = [e for e in entries if e["script_basename"] == "npm-loader.js"]
    child_entries = [e for e in entries if e["script_basename"] == "index.js"]
    return {
        "process_count": len(entries),
        "entries": entries,
        "loader_seen": bool(loader_entries),
        "app_child_seen": bool(child_entries),
        "loader_has_options": bool(loader_entries)
        and all(e["all_expected_options_present"] for e in loader_entries),
        "app_child_has_options": bool(child_entries)
        and all(e["all_expected_options_present"] for e in child_entries),
        "expected_node_options": list(node_options),
    }


from contextlib import contextmanager  # noqa: E402


@contextmanager
def disposable():
    base_dir = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-j12-policy-", dir=base_dir))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        yield root, home, work
    finally:
        shutil.rmtree(root, ignore_errors=True)


def run_arm(
    run_id: str,
    candidate: str,
    role: str,
    phase: str,
    pair_id: str,
    order_position: int,
    node_options: list[str],
    turns: int,
    lines: int,
    settle: float,
    arm_limit: float,
    checkpoint_every: int,
    results_dir: Path,
    output_path: Path,
    engine: Path,
    loader: Path,
    network: dict,
    criteria_sha: str,
    criteria: dict,
) -> dict:
    if output_path is None:
        output_path = results_dir / f"{run_id}.json"
    partial_path = output_path.with_name(output_path.stem + ".partial.json")
    start = time.monotonic()
    deadline = start + arm_limit
    load_start = read_loadavg()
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
    proc_evidence = None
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
    bad_gc = forbidden_gc_flags(node_options, criteria)
    meta = {
        "run_id": run_id,
        "arm": run_id,
        "phase": phase,
        "candidate": candidate,
        "role": role,
        "pair_id": pair_id,
        "order_position": order_position,
        "node_options": list(node_options),
        "criteria_sha256": criteria_sha,
        "forced_full_gc_flags": bad_gc,
        "no_forced_full_gc": len(bad_gc) == 0,
    }
    try:
        with disposable() as (root, home, work):
            root_ref = root
            workdir_empty_start = not any(work.iterdir())
            server_ctx = base.model_server(lines)
            server = server_ctx.__enter__()
            endpoint = f"http://127.0.0.1:{server.server_port}"
            env = base.child_env(root, home, endpoint)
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
            baseline_memory = base.whole_tree_memory(proc)
            proc_evidence = process_evidence(proc, node_options)
            base.write_json(
                partial_path,
                {
                    **meta,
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
                mem = base.whole_tree_memory(proc)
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
                        "host_load": read_loadavg(),
                    }
                    checkpoints.append(checkpoint)
                    base.write_json(
                        partial_path,
                        {
                            **meta,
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
                        f"{run_id}: turn={turn + 1}/{turns} requests={total_requests} "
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
            state = base.home_state(home, work)
            disposable_cleaned = False
        disposable_cleaned = not root_ref.exists() if root_ref else False
        load_end = read_loadavg()
        expected_markers = [f"ENDREPLY{turn:04d}" for turn in range(turns)]
        observed_markers = [row[9] for row in rows if row[10]]
        missing = [m for m in expected_markers if m not in set(observed_markers)]
        extra_requests = max(0, total_requests - extra_request_count - len(rows))
        compaction_detected = bool(state.get("compaction_detected"))
        bytes_change = base.request_bytes_change(request_bytes_points)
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
        last_request_bytes = request_bytes_points[-1][1] if request_bytes_points else None
        last_response_bytes = rows[-1][7] if rows else None
        report = {
            **meta,
            "host": "embedded ozma-js Node24",
            "engine_runtime_version": base.EXPECTED_ENGINE_VERSION,
            "entry": "original npm-loader.js (falls back to official index.js)",
            "copilot_version": base.EXPECTED_COPILOT_VERSION,
            "model": MODEL,
            "provider": "documented BYOK anthropic loopback",
            "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
            "max_output_tokens_env": base.MAX_OUTPUT_TOKENS,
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
                "last_request_bytes": last_request_bytes,
                "last_response_bytes": last_response_bytes,
            },
            "extra_provider_request_turns": extra_request_turns,
            "pending_incomplete_request": pending_request,
            "elapsed_s": elapsed,
            "peak_pss_kib": peak_pss,
            "last_turn_pss_kib": last_pss,
            "peak_rss_kib": peak_rss,
            "baseline_memory": baseline_memory,
            "host_load": {
                "start": load_start,
                "end": load_end,
                "load1_delta": (
                    round(load_end["load1"] - load_start["load1"], 2)
                    if load_end["load1"] is not None
                    and load_start["load1"] is not None
                    else None
                ),
            },
            "process_evidence": proc_evidence,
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
        load_end = read_loadavg()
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
        disposable_cleaned = root_ref is None or not root_ref.exists()
        total_requests = len(server.history) if server is not None else 0
        total_responses = (
            sum(1 for item in server.history if item.get("response_generated"))
            if server is not None
            else 0
        )
        bytes_change = base.request_bytes_change(request_bytes_points)
        report = {
            **meta,
            "host": "embedded ozma-js Node24",
            "engine_runtime_version": base.EXPECTED_ENGINE_VERSION,
            "entry": "original npm-loader.js (falls back to official index.js)",
            "copilot_version": base.EXPECTED_COPILOT_VERSION,
            "model": MODEL,
            "provider": "documented BYOK anthropic loopback",
            "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
            "max_output_tokens_env": base.MAX_OUTPUT_TOKENS,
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
            "host_load": {
                "start": load_start,
                "end": load_end,
                "load1_delta": None,
            },
            "process_evidence": proc_evidence,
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
    base.write_json(output_path, report)
    if report.get("completed"):
        if partial_path.exists():
            partial_path.unlink(missing_ok=True)
    else:
        partial = dict(report)
        partial["status"] = "timed_out" if report.get("timed_out") else "incomplete"
        partial["preserved_partial"] = True
        partial["rows_preserved"] = len(rows)
        partial["checkpoints_preserved"] = len(checkpoints)
        base.write_json(partial_path, partial)
    return report


def accounting_from_report(report: dict) -> dict:
    counts = report.get("counts_distinct", {})
    compaction = report.get("compaction", {})
    evidence = report.get("request_response_evidence", {})
    return {
        "turns_requested": report.get("turns_requested"),
        "observed_output_markers": report.get("observed_output_markers"),
        "missing_markers": report.get("missing_markers"),
        "provider_request_count": counts.get("provider_request_count"),
        "server_response_count": counts.get("server_response_count"),
        "turn_completion_request_count": counts.get("turn_completion_request_count"),
        "matched_completion_response_count": counts.get("matched_completion_response_count"),
        "extra_provider_request_count": counts.get("extra_provider_request_count"),
        "extra_provider_request_turns": report.get("extra_provider_request_turns"),
        "compaction_event_counts": compaction.get("event_counts"),
        "compaction_request_bytes_drop_events": compaction.get(
            "request_bytes_drop_events"
        ),
        "last_request_bytes": evidence.get("last_request_bytes"),
        "last_response_bytes": evidence.get("last_response_bytes"),
        "request_markers_in_provider_bodies": report.get(
            "request_markers_in_provider_bodies"
        ),
        "response_markers_in_server_responses": report.get(
            "response_markers_in_server_responses"
        ),
        "visible_marker_checks_ok": report.get("visible_marker_checks_ok"),
    }


def compact_run(report: dict, phase: str) -> dict:
    compaction = report.get("compaction", {})
    return {
        "run_id": report.get("run_id"),
        "candidate": report.get("candidate"),
        "role": report.get("role"),
        "phase": report.get("phase", phase),
        "pair_id": report.get("pair_id"),
        "order_position": report.get("order_position"),
        "node_options": report.get("node_options"),
        "completed": report.get("completed"),
        "timed_out": report.get("timed_out"),
        "failure": report.get("failure"),
        "max_prompt_tokens_env": report.get("max_prompt_tokens_env"),
        "turns_requested": report.get("turns_requested"),
        "turns_completed": report.get("turns_completed"),
        "observed_output_markers": report.get("observed_output_markers"),
        "missing_markers": report.get("missing_markers"),
        "request_markers_in_provider_bodies": report.get(
            "request_markers_in_provider_bodies"
        ),
        "response_markers_in_server_responses": report.get(
            "response_markers_in_server_responses"
        ),
        "visible_marker_checks_ok": report.get("visible_marker_checks_ok"),
        "elapsed_s": report.get("elapsed_s"),
        "peak_pss_kib": report.get("peak_pss_kib"),
        "peak_rss_kib": report.get("peak_rss_kib"),
        "last_turn_pss_kib": report.get("last_turn_pss_kib"),
        "baseline_memory": report.get("baseline_memory"),
        "counts_distinct": report.get("counts_distinct"),
        "request_response_evidence": report.get("request_response_evidence"),
        "extra_provider_request_turns": report.get("extra_provider_request_turns"),
        "compaction": {
            "observed": compaction.get("observed"),
            "detected_events": compaction.get("detected_events"),
            "events": compaction.get("events"),
            "event_counts": compaction.get("event_counts"),
            "request_bytes_drop_events": compaction.get("request_bytes_drop_events"),
            "max_request_bytes_drop": compaction.get("max_request_bytes_drop"),
            "request_bytes_monotonic_non_decreasing": compaction.get(
                "request_bytes_monotonic_non_decreasing"
            ),
            "first_request_bytes": compaction.get("first_request_bytes"),
            "last_request_bytes": compaction.get("last_request_bytes"),
            "max_prompt_tokens_env": compaction.get("max_prompt_tokens_env"),
        },
        "close": report.get("close"),
        "workspace": report.get("workspace"),
        "tool_grants": report.get("tool_grants"),
        "credentials": report.get("credentials"),
        "network": report.get("network"),
        "host_load": report.get("host_load"),
        "process_evidence": report.get("process_evidence"),
        "no_forced_full_gc": report.get("no_forced_full_gc"),
        "forced_full_gc_flags": report.get("forced_full_gc_flags"),
        "completion_checks": report.get("completion_checks"),
        "accounting": accounting_from_report(report),
        "row_count": len(report.get("rows", [])),
        "partial_preserved": report.get("partial_preserved"),
    }


def check_run(report: dict, phase: str, criteria: dict) -> dict:
    errors = []
    checks = {}
    if not report.get("completed"):
        errors.append("arm not completed")
    checks["completed"] = bool(report.get("completed"))
    close = report.get("close", {})
    checks["clean_exit"] = (
        close.get("method") == "/exit"
        and close.get("clean") is True
        and close.get("exit_status") == 0
        and close.get("signal") is None
    )
    if not checks["clean_exit"]:
        errors.append("clean /exit not observed")
    missing = report.get("missing_markers") or []
    checks["all_markers"] = not missing and report.get("observed_output_markers") == report.get(
        "turns_requested"
    )
    if missing:
        errors.append("markers missing")
    counts = report.get("counts_distinct", {})
    checks["counts_exact"] = all(
        [
            counts.get("request_count_ok") is True,
            counts.get("response_count_ok") is True,
            counts.get("output_marker_count_ok") is True,
            counts.get("provider_request_count") == counts.get("server_response_count"),
        ]
    )
    if not checks["counts_exact"]:
        errors.append("counts not exact")
    checks["prompt_markers"] = report.get("request_markers_in_provider_bodies") is True
    checks["response_markers"] = report.get("response_markers_in_server_responses") is True
    checks["visible_markers"] = report.get("visible_marker_checks_ok") is True
    for key in ("prompt_markers", "response_markers", "visible_markers"):
        if not checks[key]:
            errors.append(f"{key} check failed")
    checks["token_ceiling_1m"] = report.get("max_prompt_tokens_env") == 1_000_000
    if not checks["token_ceiling_1m"]:
        errors.append("prompt token ceiling is not 1,000,000")
    checks["no_tool_grants"] = report.get("tool_grants") == []
    if not checks["no_tool_grants"]:
        errors.append("tool grants recorded")
    creds = report.get("credentials", {})
    checks["no_credentials"] = (
        creds.get("github_token_env") is False
        and creds.get("provider_api_key_env") is False
        and creds.get("provider_bearer_token_env") is False
    )
    if not checks["no_credentials"]:
        errors.append("credential environment not empty")
    network = report.get("network", {})
    checks["loopback_only"] = (
        network.get("interfaces") == ["lo"]
        and network.get("default_route_present") is False
        and network.get("external_connect") == "denied"
        and network.get("loopback_connect") == "allowed"
    )
    if not checks["loopback_only"]:
        errors.append("network isolation check failed")
    workspace = report.get("workspace", {})
    checks["workspace_clean"] = (
        workspace.get("empty_at_start") is True
        and workspace.get("session_only_folder_confirmation") is True
        and workspace.get("workdir_unchanged") is True
        and workspace.get("trusted_folder_persisted") is False
        and workspace.get("disposable_cleaned") is True
    )
    if not checks["workspace_clean"]:
        errors.append("workspace/session confinement check failed")
    pe = report.get("process_evidence") or {}
    checks["child_inheritance"] = (
        pe.get("loader_seen") is True
        and pe.get("app_child_seen") is True
        and pe.get("loader_has_options") is True
        and pe.get("app_child_has_options") is True
    )
    if not checks["child_inheritance"]:
        errors.append("flag inheritance not verified in loader/app child")
    checks["no_forced_full_gc"] = (
        report.get("no_forced_full_gc") is True
        and report.get("forced_full_gc_flags") == []
    )
    if not checks["no_forced_full_gc"]:
        errors.append("forbidden forced-GC option present")
    checks["compaction_recorded"] = isinstance(report.get("compaction"), dict) and (
        "observed" in report.get("compaction", {})
    )
    if not checks["compaction_recorded"]:
        errors.append("compaction evidence missing")
    if phase == "final":
        compaction = report.get("compaction", {})
        checks["compaction_observed"] = (
            compaction.get("observed") is True
            and compaction.get("detected_events") is True
            and compaction.get("events", 0) >= 1
        )
        if not checks["compaction_observed"]:
            errors.append("compaction not observed in final arm")
        accounting = accounting_from_report(report)
        checks["accounting_separate"] = (
            accounting.get("provider_request_count")
            == accounting.get("server_response_count")
            and accounting.get("extra_provider_request_turns") is not None
        )
        if not checks["accounting_separate"]:
            errors.append("request/response accounting not separable")
    checks["host_load_recorded"] = bool(
        report.get("host_load", {}).get("start")
        and report.get("host_load", {}).get("end")
    )
    if not checks["host_load_recorded"]:
        errors.append("host load not recorded")
    return {"ok": not errors, "errors": errors, "checks": checks}


def run_engine_script(
    engine: Path, options: list[str], script: str, extra_env: dict | None = None
) -> tuple[int, str, str]:
    base_dir = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-j12-probe-", dir=base_dir))
    try:
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        script_path = work / "probe.js"
        script_path.write_text(script, encoding="utf-8")
        env = {
            "HOME": str(home),
            "TMPDIR": str(root),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        if extra_env:
            env.update(extra_env)
        proc = subprocess.run(
            [str(engine), *options, str(script_path)],
            env=env,
            cwd=str(work),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=20,
            text=True,
        )
        return proc.returncode, proc.stdout, proc.stderr
    finally:
        shutil.rmtree(root, ignore_errors=True)


def flags_support(engine: Path) -> dict:
    base_dir = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-j12-v8opt-", dir=base_dir))
    try:
        home = root / "home"
        home.mkdir()
        env = {
            "HOME": str(home),
            "TMPDIR": str(root),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        proc = subprocess.run(
            [str(engine), "--v8-options"],
            env=env,
            cwd=str(root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=20,
            text=True,
        )
        matched = {}
        for line in proc.stdout.splitlines():
            stripped = line.strip()
            for name in V8_FLAG_NAMES:
                if stripped.startswith(name) or f" {name}" in stripped:
                    if name not in matched:
                        matched[name] = stripped
        return {
            "command": "ozma-js --v8-options",
            "exit_status": proc.returncode,
            "supported": {name: (name in matched) for name in V8_FLAG_NAMES},
            "matched_option_lines": matched,
        }
    finally:
        shutil.rmtree(root, ignore_errors=True)


def child_inheritance_check(
    engine: Path, loader: Path, options: list[str], network: dict
) -> dict:
    root_ref = None
    child = None
    entries = None
    close_info = {"method": None, "exit_status": None, "signal": None, "forced": False}
    try:
        with disposable() as (root, home, work):
            root_ref = root
            env = base.child_env(root, home, "http://127.0.0.1:1")
            child = pexpect.spawn(
                str(engine),
                [*options, str(loader), "--disable-builtin-mcps", "--no-auto-update", "--model", MODEL],
                env=env,
                cwd=str(work),
                dimensions=(40, 120),
                maxread=65536,
                timeout=30,
            )
            proc = psutil.Process(child.pid)
            idx = child.expect(
                ["Confirm folder trust", pexpect.EOF, pexpect.TIMEOUT], timeout=30
            )
            if idx != 0:
                raise RuntimeError("trust_prompt_missing")
            child.send("\r")
            child.expect(pexpect.TIMEOUT, timeout=0.5)
            entries = process_evidence(proc, options)
            try:
                child.send("\x03")
                time.sleep(0.1)
                child.send("\x03")
                child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=3)
                if child.isalive():
                    child.close(force=True)
                    close_info["method"] = "ctrl_c_twice_forced"
                    close_info["forced"] = True
                else:
                    child.close()
                    close_info["method"] = "ctrl_c_twice"
            except Exception:
                child.close(force=True)
                close_info["method"] = "forced"
                close_info["forced"] = True
            close_info["exit_status"] = child.exitstatus
            close_info["signal"] = child.signalstatus
            disposable_cleaned = False
        disposable_cleaned = not root_ref.exists() if root_ref else False
        return {
            "options": list(options),
            "process_evidence": entries,
            "child_inherited_options": bool(
                entries
                and entries.get("loader_has_options")
                and entries.get("app_child_has_options")
            ),
            "close_after_trust_screen": close_info,
            "disposable_cleaned": disposable_cleaned,
            "network": network,
        }
    finally:
        if child is not None and child.isalive():
            try:
                child.close(force=True)
            except Exception:
                pass


def preflight(
    engine: Path,
    package_root: Path,
    loader: Path,
    criteria: dict,
    criteria_sha: str,
    criteria_raw: bytes,
    results_dir: Path,
    network: dict,
    env_info: dict,
) -> dict:
    freeze = verify_frozen(criteria_sha, criteria_raw, results_dir)
    support = flags_support(engine)
    probe_script = (
        'console.log(JSON.stringify({execArgv: process.execArgv, '
        'node: process.version}));'
    )
    acceptance = {}
    node_options_allow = {}
    for candidate in criteria["screening"]["candidates"]:
        name = candidate["name"]
        options = candidate["node_options"]
        rc, out, err = run_engine_script(engine, options, probe_script)
        parsed = None
        try:
            parsed = json.loads(out.strip())
        except ValueError:
            parsed = None
        acceptance[name] = {
            "node_options": options,
            "exit_status": rc,
            "exec_argv_matches": bool(parsed and parsed.get("execArgv") == options),
            "runtime_version": parsed.get("node") if parsed else None,
            "stderr_empty": err == "",
        }
        for opt in options:
            if opt in node_options_allow:
                continue
            rc_opt, _out_opt, err_opt = run_engine_script(
                engine, [], probe_script, {"NODE_OPTIONS": opt}
            )
            node_options_allow[opt] = {
                "allowed": rc_opt == 0,
                "exit_status": rc_opt,
                "disallowed_message": "not allowed in NODE_OPTIONS" in err_opt,
            }
    bad_rc, _bad_out, bad_err = run_engine_script(
        engine, ["--not-a-real-flag"], probe_script
    )
    invalid_rejected = bad_rc != 0 and "bad option" in bad_err
    inherit_options = ["--heap-growing-percent=20", "--max-semi-space-size=8"]
    inheritance = child_inheritance_check(engine, loader, inherit_options, network)
    pkg = package_after(engine, package_root, env_info)
    report = {
        "phase": "preflight",
        "criteria_sha256": criteria_sha,
        "frozen": freeze,
        "engine": {
            "runtime_version": env_info["engine_version"],
            "sha256": env_info["engine_sha256"],
            "entry": "original npm-loader.js",
        },
        "package": pkg,
        "flags_support": support,
        "runtime_acceptance": acceptance,
        "node_options_allowlist": node_options_allow,
        "invalid_flag_rejected": {
            "option": "--not-a-real-flag",
            "exit_status": bad_rc,
            "bad_option_message": "bad option" in bad_err,
            "rejected": invalid_rejected,
        },
        "child_inheritance": inheritance,
        "no_forced_full_gc": all(
            not forbidden_gc_flags(c["node_options"], criteria)
            for c in criteria["screening"]["candidates"]
        ),
        "network": network,
    }
    base.write_json(results_dir / "preflight.json", report)
    print(
        "preflight: flags_supported="
        f"{sum(1 for v in support['supported'].values() if v)}/{len(support['supported'])} "
        f"child_inherited={inheritance['child_inherited_options']} "
        f"invalid_rejected={invalid_rejected} package_unchanged={pkg['unchanged']}",
        flush=True,
    )
    return report


def summary_header(criteria: dict, criteria_sha: str, phase: str) -> dict:
    return {
        "phase": phase,
        "criteria_sha256": criteria_sha,
        "criteria_schema": criteria["schema"],
        "research": (
            "J12 policy: embedded Node 24 + original npm-loader.js, "
            "V8 intermediate memory policy screening and paired evaluation"
        ),
        "no_forced_full_gc": criteria["constraints"]["no_forced_full_gc"],
        "native_ownership_claim": False,
        "live_release_claim": False,
    }


def run_screen(
    args,
    engine: Path,
    package_root: Path,
    loader: Path,
    criteria: dict,
    criteria_sha: str,
    criteria_raw: bytes,
    results_dir: Path,
    network: dict,
    env_info: dict,
) -> int:
    verify_frozen(criteria_sha, criteria_raw, results_dir)
    screen = criteria["screening"]
    turns = args.turns or screen["turns"]
    lines = args.lines or screen["lines_per_response"]
    baseline_name = screen["baseline"]["name"]
    baseline_options = list(screen["baseline"]["node_options"])
    runs_compact: list[dict] = []
    all_ok = True
    summary_path = results_dir / "screening_runs.json"
    write_incremental = lambda: base.write_json(
        summary_path,
        {
            **summary_header(criteria, criteria_sha, "screening"),
            "turns_requested": turns,
            "lines_per_response": lines,
            "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
            "baseline": {"name": baseline_name, "node_options": baseline_options},
            "runs": runs_compact,
            "runs_completed": len(runs_compact),
        },
    )
    write_incremental()
    candidates = list(screen["candidates"])
    if args.only_candidate:
        wanted = {item.strip() for item in args.only_candidate.split(",") if item.strip()}
        known = {c["name"] for c in candidates}
        unknown = sorted(wanted - known)
        if unknown:
            raise SystemExit(f"unknown candidate(s) for --only-candidate: {unknown}")
        candidates = [c for c in candidates if c["name"] in wanted]
    for idx, candidate in enumerate(candidates):
        name = candidate["name"]
        options = list(candidate["node_options"])
        pair_id = f"screen_{name}"
        order = (
            [("baseline", baseline_name, baseline_options), ("candidate", name, options)]
            if idx % 2 == 0
            else [("candidate", name, options), ("baseline", baseline_name, baseline_options)]
        )
        for pos, (role, arm_name, arm_options) in enumerate(order, 1):
            run_id = f"screen_{name}_{role}"
            output_path = results_dir / f"{run_id}.json"
            print(
                f"START {run_id} role={role} options={arm_options} load={read_loadavg()['load1']}",
                flush=True,
            )
            report = run_arm(
                run_id=run_id,
                candidate=name,
                role=role,
                phase="screening",
                pair_id=pair_id,
                order_position=pos,
                node_options=arm_options,
                turns=turns,
                lines=lines,
                settle=args.settle,
                arm_limit=args.arm_limit,
                checkpoint_every=args.checkpoint_every,
                results_dir=results_dir,
                output_path=output_path,
                engine=engine,
                loader=loader,
                network=network,
                criteria_sha=criteria_sha,
                criteria=criteria,
            )
            check = check_run(report, "screening", criteria)
            report["completion_checks"] = check
            base.write_json(output_path, report)
            all_ok = all_ok and check["ok"]
            runs_compact.append(compact_run(report, "screening"))
            write_incremental()
            print(
                f"DONE {run_id} ok={check['ok']} peak_pss_kib={report['peak_pss_kib']} "
                f"elapsed_s={report['elapsed_s']} checks={check['errors']}",
                flush=True,
            )
    pkg = package_after(engine, package_root, env_info)
    summary = {
        **summary_header(criteria, criteria_sha, "screening"),
        "turns_requested": turns,
        "lines_per_response": lines,
        "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
        "baseline": {"name": baseline_name, "node_options": baseline_options},
        "runs": runs_compact,
        "runs_completed": len(runs_compact),
        "package": pkg,
        "network": network,
        "all_runs_valid": all_ok and pkg["unchanged"],
    }
    base.write_json(summary_path, summary)
    return 0 if summary["all_runs_valid"] else 1


def run_final(
    args,
    engine: Path,
    package_root: Path,
    loader: Path,
    criteria: dict,
    criteria_sha: str,
    criteria_raw: bytes,
    results_dir: Path,
    network: dict,
    env_info: dict,
) -> int:
    verify_frozen(criteria_sha, criteria_raw, results_dir)
    selection_path = results_dir / "selection.json"
    if not selection_path.is_file():
        raise SystemExit("selection.json missing: run Rust selector first")
    selection = json.loads(selection_path.read_text())
    if selection.get("criteria_sha256") != criteria_sha:
        raise SystemExit("selection criteria hash mismatch")
    selected_name = selection["selected"]["name"]
    selected_options = list(selection["selected"]["node_options"])
    final = criteria["final"]
    turns = args.turns or final["turns"]
    lines = args.lines or final["lines_per_response"]
    runs_compact: list[dict] = []
    all_ok = True
    summary_path = results_dir / "final_runs.json"
    order_sequence = []
    for pair in final["pairs"]:
        for pos, role in enumerate(pair["order"], 1):
            order_sequence.append(
                {
                    "pair_id": pair["pair_id"],
                    "order_position": pos,
                    "role": role,
                    "run_id": f"final_{pair['pair_id']}_{role}",
                }
            )
    write_incremental = lambda: base.write_json(
        summary_path,
        {
            **summary_header(criteria, criteria_sha, "final"),
            "turns_requested": turns,
            "lines_per_response": lines,
            "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
            "selected": {"name": selected_name, "node_options": selected_options},
            "sequence": order_sequence,
            "runs": runs_compact,
            "runs_completed": len(runs_compact),
        },
    )
    write_incremental()
    for entry in order_sequence:
        role = entry["role"]
        if role == "default":
            options = []
            arm_candidate = "default"
        else:
            options = selected_options
            arm_candidate = selected_name
        run_id = entry["run_id"]
        print(
            f"START {run_id} role={role} options={options} load={read_loadavg()['load1']}",
            flush=True,
        )
        report = run_arm(
            run_id=run_id,
            candidate=arm_candidate,
            role=role,
            phase="final",
            pair_id=entry["pair_id"],
            order_position=entry["order_position"],
            node_options=options,
            turns=turns,
            lines=lines,
            settle=args.settle,
            arm_limit=args.arm_limit,
            checkpoint_every=args.checkpoint_every,
            results_dir=results_dir,
            output_path=results_dir / f"{run_id}.json",
            engine=engine,
            loader=loader,
            network=network,
            criteria_sha=criteria_sha,
            criteria=criteria,
        )
        check = check_run(report, "final", criteria)
        report["completion_checks"] = check
        base.write_json(results_dir / f"{run_id}.json", report)
        all_ok = all_ok and check["ok"]
        runs_compact.append(compact_run(report, "final"))
        write_incremental()
        print(
            f"DONE {run_id} ok={check['ok']} peak_pss_kib={report['peak_pss_kib']} "
            f"elapsed_s={report['elapsed_s']} checks={check['errors']}",
            flush=True,
        )
    pkg = package_after(engine, package_root, env_info)
    summary = {
        **summary_header(criteria, criteria_sha, "final"),
        "turns_requested": turns,
        "lines_per_response": lines,
        "max_prompt_tokens_env": MAX_PROMPT_TOKENS,
        "selected": {"name": selected_name, "node_options": selected_options},
        "default": {"name": "default", "node_options": []},
        "sequence": order_sequence,
        "runs": runs_compact,
        "runs_completed": len(runs_compact),
        "package": pkg,
        "network": network,
        "all_runs_valid": all_ok and pkg["unchanged"],
    }
    base.write_json(summary_path, summary)
    return 0 if summary["all_runs_valid"] else 1


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=("freeze", "preflight", "screen", "final", "net-check-only"),
        default="screen",
    )
    parser.add_argument("--engine24", type=Path, default=base.DEFAULT_ENGINE24)
    parser.add_argument("--package", type=Path, default=base.DEFAULT_PACKAGE)
    parser.add_argument("--criteria", type=Path, default=HERE / "criteria.json")
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--arm-limit", type=float, default=12 * 60)
    parser.add_argument("--turns", type=int, default=None)
    parser.add_argument("--lines", type=int, default=None)
    parser.add_argument("--settle", type=float, default=0.02)
    parser.add_argument("--checkpoint-every", type=int, default=10)
    parser.add_argument("--only-candidate", type=str, default=None)
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    args.results_dir.mkdir(parents=True, exist_ok=True)
    if args.mode == "net-check-only":
        network = base.enforce_network_policy()
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    criteria, criteria_sha, criteria_raw = load_criteria(args.criteria)
    if args.mode == "freeze":
        freeze = freeze_criteria(args.criteria, args.results_dir)
        print(json.dumps(freeze, indent=2, sort_keys=True))
        return 0
    network = base.enforce_network_policy()
    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    env_info = validate_environment(engine, package_root)
    if args.checkpoint_every == 10 and args.turns == 20:
        args.checkpoint_every = 5
    if args.checkpoint_every == 10 and args.turns == 100:
        args.checkpoint_every = 10
    if args.mode == "preflight":
        preflight(
            engine,
            package_root,
            env_info["loader"],
            criteria,
            criteria_sha,
            criteria_raw,
            args.results_dir,
            network,
            env_info,
        )
        return 0
    if args.mode == "screen":
        return run_screen(
            args,
            engine,
            package_root,
            env_info["loader"],
            criteria,
            criteria_sha,
            criteria_raw,
            args.results_dir,
            network,
            env_info,
        )
    if args.mode == "final":
        return run_final(
            args,
            engine,
            package_root,
            env_info["loader"],
            criteria,
            criteria_sha,
            criteria_raw,
            args.results_dir,
            network,
            env_info,
        )
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
