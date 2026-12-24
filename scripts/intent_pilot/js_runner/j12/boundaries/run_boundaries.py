#!/usr/bin/env python3
"""J12 measured PTY run for Copilot 1.0.63 npm-loader.js via embedded Node24.

Only this directory is written. The runner reuses the pinned session/newer
experiment helpers (`pty_engine24.py`) for its loopback-only `unshare -Urn`
network policy, disposable HOME/work directory, synthetic Anthropic Messages
loopback provider, whole-tree memory sampling and workspace checks.

Two separate modes are supported:

  attribution  diagnostic preload enabled with immediate-caller attribution.
               Counts/digests/edges are collected; elapsed time is diagnostic
               only and is not used for timing claims.
  timing       original application with no diagnostic preload. Elapsed and
               memory are recorded separately from attribution data.

The application package, engine binary and all sibling files are read-only and
verified before and after. No credentials, ambient environment, tool grants or
real prompts are used; the synthetic model returns fixed generated code and an
end marker for each short synthetic prompt.
"""

from __future__ import annotations

import argparse
import errno
import hashlib
import json
import os
import re
import shutil
import sys
import time
from pathlib import Path

import pexpect
import psutil

HERE = Path(__file__).resolve().parent
NEWER = (HERE.parent.parent / "session" / "newer").resolve()
sys.path.insert(0, str(NEWER))
import pty_engine24 as base  # noqa: E402

PRELOAD = (HERE / "boundaries_preload.cjs").resolve()
DEFAULT_ENGINE = Path(
    "/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js"
)
DEFAULT_PACKAGE = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot"
)
MODEL = base.MODEL
DEFAULT_TURNS = 20
DEFAULT_LINES = 1000
DEFAULT_SETTLE = 0.02
DEFAULT_ARM_LIMIT = 600.0
DEFAULT_CHECKPOINT_EVERY = 5
ROW_FIELDS = [
    "turn",
    "request_marker",
    "request_marker_in_body",
    "new_requests",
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
    "Separate J12 boundaries research only under j12/boundaries; sibling files, upstream session/newer files, pinned package and engine were not edited.",
    "No credentials, GitHub login/token, provider API key/bearer token, ambient environment, real prompts or tool grants were used.",
    "Folder confirmation is session-only in a disposable empty directory; synthetic replies contain generated code text only and no tools were exercised.",
    "Loopback-only network policy applies only to this probe's private user/network namespace.",
    "Diagnostic counts describe this pinned Linux x86-64 Copilot 1.0.63 npm-loader.js fallback under embedded Node v24.22.1 and a synthetic 1,000-line response; no semantic equivalence, production performance or update compatibility is claimed.",
    "Attribution and timing runs are separate; attribution-run elapsed time is not used for timing.",
]
FORBIDDEN = [r"/tmp/", r"/home/", r"/applications/", r"Bearer\s", r"HOME="]
FORBIDDEN_SUBSTRINGS = ["ozma-js-newer", "ozma-engine24"]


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


def check_sanitized(obj: dict) -> list[str]:
    text = json.dumps(obj, sort_keys=True)
    errors = []
    for pattern in FORBIDDEN:
        if re.search(pattern, text):
            errors.append(f"forbidden_pattern:{pattern}")
    for needle in FORBIDDEN_SUBSTRINGS:
        if needle in text:
            errors.append(f"forbidden_substring:{needle}")
    return errors


def run_mode(
    mode: str,
    turns: int,
    lines: int,
    settle: float,
    arm_limit: float,
    checkpoint_every: int,
    output_path: Path,
    engine: Path,
    package_root: Path,
    network: dict,
    preload_sha: str,
    preload_path: Path,
) -> dict:
    loader = package_root / "npm-loader.js"
    start = time.monotonic()
    deadline = start + arm_limit
    rows: list[list] = []
    missing_markers: list[str] = []
    extra_request_turns: list[dict] = []
    extra_request_count = 0
    matched_responses = 0
    marker_checks = 0
    peak_pss = 0
    peak_rss = 0
    last_pss = 0
    request_bytes_points: list[tuple[int, int]] = []
    baseline_memory = None
    pending_request = None
    arm_error = None
    timed_out = False
    eof_seen = False
    close_method = None
    close_clean = False
    exit_status = None
    signalstatus = None
    trust_prompt_seen = False
    workdir_empty_start = False
    state = {}
    preload_report = None
    preload_report_errors: list[str] = []
    partial_path = output_path.with_name(output_path.stem + ".partial.json")
    root_ref = None
    child = None
    server_ctx = None
    server = None
    server_closed = False
    elapsed = 0.0
    try:
        with base.disposable() as (root, home, work):
            root_ref = root
            workdir_empty_start = not any(work.iterdir())
            server_ctx = base.model_server(lines)
            server = server_ctx.__enter__()
            endpoint = f"http://127.0.0.1:{server.server_port}"
            env = base.child_env(root, home, endpoint)
            env["OZMA_J12_PACKAGE_ROOT"] = str(package_root)
            preload_report_path = root / "j12_preload_report.json"
            node_options: list[str] = []
            if mode == "attribution":
                env["OZMA_J12_BOUNDARIES"] = "1"
                env["OZMA_J12_ATTRIBUTION"] = "1"
                env["OZMA_J12_OUT"] = str(preload_report_path)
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
                f"mode={mode} launching embedded {base.EXPECTED_ENGINE_VERSION} "
                f"turns={turns} lines={lines} preload={mode == 'attribution'}",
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
            baseline_memory = base.whole_tree_memory(proc)
            write_json(
                partial_path,
                {
                    "mode": mode,
                    "status": "running",
                    "turns_requested": turns,
                    "lines_per_response": lines,
                    "turns_completed": 0,
                    "elapsed_s": 0.0,
                    "rows": rows,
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
                visible_ok = True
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
                if not request_marker_present and arm_error is None:
                    arm_error = "prompt_marker_missing"
                if not response_matched:
                    if arm_error is None:
                        arm_error = "response_marker_mismatch"
                else:
                    matched_responses += 1
                request_bytes = int(record.get("request_bytes", 0) or 0)
                response_bytes = int(record.get("response_bytes", 0) or 0)
                if request_marker_present:
                    request_bytes_points.append((turn, request_bytes))
                rows.append(
                    [
                        turn,
                        request_marker,
                        request_marker_present,
                        len(recent),
                        request_bytes,
                        record.get("response_marker"),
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
                    write_json(
                        partial_path,
                        {
                            "mode": mode,
                            "status": "running",
                            "turns_requested": turns,
                            "lines_per_response": lines,
                            "turns_completed": turn + 1,
                            "elapsed_s": elapsed,
                            "last_marker": expected_marker,
                            "request_count_observed": total_requests,
                            "response_count_observed": total_responses,
                            "rows": rows,
                        },
                    )
                    print(
                        f"mode={mode} turn={turn + 1}/{turns} "
                        f"requests={total_requests} responses={total_responses} "
                        f"request_bytes={request_bytes} pss_kib={mem['pss_kib']} "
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
                if not close_clean and arm_error is None:
                    arm_error = "unclean_exit"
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
            if mode == "attribution":
                if preload_report_path.is_file():
                    try:
                        preload_report = json.loads(
                            preload_report_path.read_text(encoding="utf-8")
                        )
                        preload_report_errors = check_sanitized(preload_report)
                    except (OSError, ValueError):
                        preload_report = None
                        preload_report_errors = ["preload_report_unreadable"]
                else:
                    preload_report_errors = ["preload_report_missing"]
                if preload_report is None and arm_error is None:
                    arm_error = "preload_report_missing"
                if preload_report_errors and arm_error is None:
                    arm_error = "preload_report_unsanitized"
        disposable_cleaned = not root_ref.exists() if root_ref else False
        missing = [
            f"ENDREPLY{turn:04d}"
            for turn in range(turns)
            if turn >= len(rows)
        ]
        request_count_ok = all(row[3] >= 1 for row in rows) and len(rows) == turns
        response_count_ok = matched_responses == turns
        marker_ok = not missing
        bytes_change = base.request_bytes_change(request_bytes_points)
        compaction_detected = bool(state.get("compaction_detected"))
        compaction_observed = bool(
            compaction_detected
            or not bytes_change["request_bytes_monotonic_non_decreasing"]
        )
        if (
            extra_request_count
            and not compaction_observed
            and arm_error is None
        ):
            arm_error = "unexpected_extra_requests_without_compaction"
        completed = (
            arm_error is None
            and not timed_out
            and len(rows) == turns
            and marker_checks == turns
            and close_clean
            and request_count_ok
            and response_count_ok
            and marker_ok
            and total_responses == total_requests
            and matched_responses == turns
            and (
                mode != "attribution"
                or (
                    preload_report is not None
                    and not preload_report_errors
                )
            )
        )
        report = {
            "research": "J12 measured string-birth boundaries diagnostic",
            "mode": mode,
            "status": "finished" if completed else "incomplete",
            "model": MODEL,
            "host": "embedded ozma-js Node24",
            "engine": {
                "runtime_version": base.EXPECTED_ENGINE_VERSION,
                "sha256": sha256_file(engine),
                "entry": "original npm-loader.js (Node24 fallback to official index.js)",
            },
            "package": {
                "version": base.EXPECTED_COPILOT_VERSION,
                "loader_sha256": base.EXPECTED_LOADER_SHA256,
                "index_sha256": base.EXPECTED_INDEX_SHA256,
                "app_sha256": base.EXPECTED_APP_SHA256,
                "tree_sha256_before": None,
            },
            "preload": {
                "enabled": mode == "attribution",
                "file_sha256": preload_sha,
                "caller_attribution_requested": mode == "attribution",
                "report": preload_report,
                "report_sanitization_errors": preload_report_errors,
            },
            "run": {
                "turns_requested": turns,
                "lines_per_response": lines,
                "settle_s": settle,
                "arm_limit_seconds": arm_limit,
                "completed": completed,
                "timed_out": timed_out,
                "failure": arm_error,
                "turns_completed": len(rows),
                "visible_markers_checked": marker_checks,
                "missing_markers": missing,
                "missing_marker_count": len(missing),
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
                "pending_incomplete_request": pending_request,
                "elapsed_s": elapsed,
                "elapsed_note": (
                    "diagnostic only; attribution elapsed is not used for timing"
                    if mode == "attribution"
                    else "separate timing-only run with no diagnostic preload"
                ),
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
                "row_fields": ROW_FIELDS,
                "rows": rows,
                "partial_preserved": not completed,
            },
            "limits": LIMITS,
        }
        checks = []
        if not completed:
            checks.append("run not completed")
        if not close_clean:
            checks.append("clean /exit not observed")
        if missing:
            checks.append("markers missing")
        if report["run"]["workspace"]["trusted_folder_persisted"] is not False:
            checks.append("trusted folder persisted")
        if report["run"]["workspace"]["workdir_unchanged"] is not True:
            checks.append("workdir changed")
        if report["run"]["workspace"]["disposable_cleaned"] is not True:
            checks.append("disposable root not cleaned")
        if mode == "attribution" and preload_report is not None:
            if preload_report.get("ops_failed"):
                checks.append("preload op wrap failed")
            if preload_report.get("content_retained") is not False:
                checks.append("content retention flag unexpected")
        report["completion_checks"] = {"ok": not checks, "errors": checks}
        sanitizer_errors = check_sanitized(report)
        if sanitizer_errors:
            report["completion_checks"]["ok"] = False
            report["completion_checks"]["errors"].extend(sanitizer_errors)
            report["status"] = "incomplete"
        write_json(output_path, report)
        if completed and not sanitizer_errors:
            partial_path.unlink(missing_ok=True)
        else:
            partial = dict(report)
            partial["status"] = "incomplete"
            partial["rows_preserved"] = len(rows)
            write_json(partial_path, partial)
        return report
    except Exception as exc:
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
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass
            server_closed = True
        report = {
            "research": "J12 measured string-birth boundaries diagnostic",
            "mode": mode,
            "status": "incomplete",
            "failure": f"exception_{type(exc).__name__}",
            "engine": {
                "runtime_version": base.EXPECTED_ENGINE_VERSION,
                "sha256": sha256_file(engine),
            },
            "preload": {
                "enabled": mode == "attribution",
                "file_sha256": preload_sha,
                "report": preload_report,
                "report_sanitization_errors": preload_report_errors,
            },
            "run": {
                "turns_requested": turns,
                "lines_per_response": lines,
                "completed": False,
                "timed_out": timed_out,
                "failure": f"exception_{type(exc).__name__}",
                "turns_completed": len(rows),
                "elapsed_s": elapsed,
                "rows": rows,
                "close": {
                    "method": close_method,
                    "clean": False,
                    "exit_status": exit_status,
                    "signal": signalstatus,
                },
                "workspace": {
                    "disposable_cleaned": disposable_cleaned,
                    "workdir_unchanged": state.get("workdir_unchanged"),
                    "trusted_folder_persisted": state.get(
                        "trusted_folder_persisted"
                    ),
                },
                "network": network,
                "credentials": {
                    "github_token_env": False,
                    "provider_api_key_env": False,
                    "provider_bearer_token_env": False,
                },
                "tool_grants": [],
            },
            "limits": LIMITS,
        }
        report["completion_checks"] = {
            "ok": False,
            "errors": [f"exception_{type(exc).__name__}"],
        }
        write_json(output_path, report)
        return report
    finally:
        if server_ctx is not None and not server_closed:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--preload", type=Path, default=PRELOAD)
    parser.add_argument("--results-dir", type=Path, default=HERE / "results")
    parser.add_argument("--mode", choices=("attribution", "timing"), default="attribution")
    parser.add_argument("--turns", type=int, default=DEFAULT_TURNS)
    parser.add_argument("--lines", type=int, default=DEFAULT_LINES)
    parser.add_argument("--settle", type=float, default=DEFAULT_SETTLE)
    parser.add_argument("--arm-limit", type=float, default=DEFAULT_ARM_LIMIT)
    parser.add_argument(
        "--checkpoint-every", type=int, default=DEFAULT_CHECKPOINT_EVERY
    )
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    network = base.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0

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
    output = args.output
    if output is None:
        args.results_dir.mkdir(parents=True, exist_ok=True)
        output = args.results_dir / f"boundaries_{args.mode}.json"
    output = output.resolve()
    report = run_mode(
        args.mode,
        args.turns,
        args.lines,
        args.settle,
        args.arm_limit,
        args.checkpoint_every,
        output,
        engine,
        package_root,
        network,
        preload_sha,
        preload_path,
    )
    after = {
        "loader": sha256_file(loader),
        "index": sha256_file(index),
        "app": sha256_file(app),
    }
    tree_after, tree_count_after = base.tree_digest(package_root)
    untouched = (
        after == before
        and tree_after == tree_before
        and tree_count_after == tree_count
    )
    report["package"] = {
        "version": base.EXPECTED_COPILOT_VERSION,
        "commit": package_json.get("buildMetadata", {}).get("gitCommit"),
        "loader_sha256": before["loader"],
        "index_sha256": before["index"],
        "app_sha256": before["app"],
        "tree_sha256_before": tree_before,
        "tree_sha256_after": tree_after,
        "file_count": tree_count,
        "unchanged": untouched,
    }
    report["engine"]["unchanged_sha256"] = sha256_file(engine)
    report["inputs_unchanged"] = untouched
    if not untouched:
        report["completion_checks"]["ok"] = False
        report["completion_checks"]["errors"].append("package tree changed")
        report["status"] = "incomplete"
    sanitizer_errors = check_sanitized(report)
    if sanitizer_errors:
        report["completion_checks"]["ok"] = False
        report["completion_checks"]["errors"].extend(sanitizer_errors)
        report["status"] = "incomplete"
    write_json(output, report)
    run_summary = report.get("run", {})
    counts_summary = run_summary.get("counts", {})
    print(
        f"mode={args.mode} completed={run_summary.get('completed')} "
        f"clean_exit={run_summary.get('close', {}).get('clean')} "
        f"turns={run_summary.get('turns_completed')}/{args.turns} "
        f"requests={counts_summary.get('provider_request_count')} "
        f"responses={counts_summary.get('server_response_count')} "
        f"elapsed_s={run_summary.get('elapsed_s')} "
        f"package_unchanged={untouched} checks_ok={report['completion_checks']['ok']}",
        flush=True,
    )
    if args.mode == "attribution" and report["preload"].get("report"):
        pre = report["preload"]["report"]
        print(
            "preload "
            + json.dumps(
                {
                    "ops_wrapped": len(pre.get("ops_wrapped", [])),
                    "ops_failed": pre.get("ops_failed", []),
                    "totals": pre.get("totals", {}),
                },
                sort_keys=True,
            ),
            flush=True,
        )
    return 0 if report["completion_checks"]["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
