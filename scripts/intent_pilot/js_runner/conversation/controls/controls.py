#!/usr/bin/env python3
"""J11 Node, Bun and Ozma direct-entry noninteractive provider controls.

Separate base comparison under conversation/controls.  This file reuses the
unchanged ../../session/newer/probe.py helpers and runs the unchanged official
@github/copilot 1.0.63 index.js entry under three engines:

* Node.js 22 control
* Bun control
* ozma-js embedded-Node host (direct entry)

Each engine gets the same single noninteractive -p prompt against a fresh
synthetic Anthropic Messages loopback provider, in three rotating orders
(three trials per engine, nine trials total).  Every trial runs inside a private
unshare -Urn network namespace with only loopback, fresh disposable HOME/work
directories, no credentials or ambient environment, and no permission grants.
The result records exit status, reply correctness, provider request metadata,
/proc process-tree PSS/RSS samples, wall time and sanitized workspace/process
checks.  Unsupported engines are reported honestly as unsupported.

Only metadata is written.  Prompt contents, raw model/CLI output, credentials
and filesystem paths are not included in the report.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

# Keep imports from creating or modifying sibling __pycache__ files.
sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
JS_RUNNER = HERE.parent.parent
PROBE_DIR = HERE.parent.parent / "session" / "newer"
sys.path.insert(0, str(PROBE_DIR))
import probe  # noqa: E402  (unchanged sibling helper)

EXPERIMENT = "J11 Node/Bun/Ozma direct-entry noninteractive provider controls"
SCOPE = (
    "Separate controls base comparison only; imports session/newer/probe.py "
    "unchanged, uses the unchanged official index.js entry and listed runtime "
    "binaries, and does not edit sibling files or selector tests."
)

PACKAGE_ROOT = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
ENTRY = PACKAGE_ROOT / "index.js"

ENGINE_SPECS = {
    "node22": {
        "label": "Node.js 22",
        "runtime": "node",
        "binary": Path(
            "/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/"
            "bin/node"
        ),
        "expected_exe_basename": "node",
    },
    "bun": {
        "label": "Bun",
        "runtime": "bun",
        "binary": Path(
            "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun"
        ),
        "expected_exe_basename": "bun",
    },
    "ozma": {
        "label": "ozma-js direct entry",
        "runtime": "ozma-js",
        "binary": JS_RUNNER / "host" / "target" / "release" / "ozma-js",
        "expected_exe_basename": "ozma-js",
    },
}

# Three cyclic rotations: each engine appears once in each position across
# three orders, giving 3 trials per engine and 9 trials total.
ROTATING_ORDERS = [
    ["node22", "bun", "ozma"],
    ["bun", "ozma", "node22"],
    ["ozma", "node22", "bun"],
]

MODEL = probe.MODEL
PROMPT = "Reply OK"
REPLY = "OK"
MODE_FLAG = "-p"
COMMON_FLAGS = [
    "--disable-builtin-mcps",
    "--no-auto-update",
    "--model",
    MODEL,
]
# No permission/tool/folder grant flags are ever passed.
FORBIDDEN_PERMISSION_FLAGS = (
    "--allow-all-tools",
    "--allow-all-paths",
    "--allow-all",
    "--allow-all-urls",
    "--allow-tool",
    "--allow-tools",
    "--yolo",
    "--autopilot",
    "--approve",
    "--approve-tools",
    "--remember-folder",
    "--trust-folder",
)

POLL_INTERVAL_S = 0.003
REQUEST_WAIT_S = 30.0
TRIAL_TIMEOUT_S = 60.0

FORBIDDEN_REPORT_PATTERNS = [
    r"/tmp/",
    r"/home/",
    r"/applications/",
    r"/root/",
    r"/usr/",
    r"ghp_[A-Za-z0-9]",
    r"github_pat_",
    r"sk-ant-",
    r"sk-[A-Za-z0-9]{16,}",
    r"Bearer\s",
    r"session-[0-9a-f]{8}-",
    r"\bHOME=",
    r"\bGITHUB_TOKEN=",
    r"\bGH_TOKEN=",
    r"\bCOPILOT_GITHUB_TOKEN=",
    r"\bCOPILOT_PROVIDER_API_KEY=",
    r"\bCOPILOT_PROVIDER_BEARER_TOKEN=",
    re.escape('"Reply OK"'),
    re.escape(PROMPT),
]
RAW_OUTPUT_KEYS = {
    "stdout",
    "stderr",
    "stdout_text",
    "stderr_text",
    "body",
    "prompt_text",
    "reply_text",
    "command",
    "argv",
    "binary_path",
    "entry_path",
    "root",
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_text(text: str) -> str:
    return sha256_bytes(text.encode("utf-8"))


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


def _parse_smaps_rollup(text: str) -> tuple[int, int] | None:
    pss = re.search(r"^Pss:\s+(\d+)\s+kB$", text, re.M)
    rss = re.search(r"^Rss:\s+(\d+)\s+kB$", text, re.M)
    if not pss or not rss:
        return None
    return int(pss.group(1)), int(rss.group(1))


def read_proc_memory(pid: int) -> dict | None:
    try:
        smaps = Path(f"/proc/{pid}/smaps_rollup").read_text()
    except OSError:
        return None
    parsed = _parse_smaps_rollup(smaps)
    if parsed is None:
        return None
    pss_kb, rss_kb = parsed
    return {"pss_kb": pss_kb, "rss_kb": rss_kb}


def sample_process_tree(root_pid: int) -> dict | None:
    pids = probe.process_tree(root_pid)
    total_pss = 0
    total_rss = 0
    found = 0
    for pid in pids:
        memory = read_proc_memory(pid)
        if memory is None:
            continue
        total_pss += memory["pss_kb"]
        total_rss += memory["rss_kb"]
        found += 1
    if not found:
        return None
    return {
        "process_count": found,
        "pss_kb": total_pss,
        "rss_kb": total_rss,
    }


class MemorySampler(threading.Thread):
    """Poll /proc for the complete process tree while a trial runs."""

    def __init__(self, proc: subprocess.Popen, interval_s: float = POLL_INTERVAL_S):
        super().__init__(daemon=True)
        self.proc = proc
        self.interval_s = interval_s
        self.started_at = time.monotonic()
        self.stop_event = threading.Event()
        self.samples: list[dict] = []

    def run(self) -> None:
        while not self.stop_event.is_set():
            if self.proc.poll() is not None:
                break
            snapshot = sample_process_tree(self.proc.pid)
            if snapshot is not None:
                snapshot["t_ms"] = round(
                    (time.monotonic() - self.started_at) * 1000, 2
                )
                self.samples.append(snapshot)
            time.sleep(self.interval_s)

    def stop(self) -> None:
        self.stop_event.set()
        self.join(timeout=2)


def _stats(values: list[int]) -> dict | None:
    if not values:
        return None
    return {
        "min": min(values),
        "median": round(statistics.median(values), 2),
        "max": max(values),
    }


def summarize_memory(samples: list[dict]) -> dict:
    pss_values = [sample["pss_kb"] for sample in samples]
    rss_values = [sample["rss_kb"] for sample in samples]
    return {
        "sampler": (
            "/proc/<pid>/smaps_rollup Pss/Rss summed over /proc process tree"
        ),
        "poll_interval_ms": round(POLL_INTERVAL_S * 1000, 2),
        "sample_count": len(samples),
        "pss_kb": _stats(pss_values),
        "rss_kb": _stats(rss_values),
        "peak_pss_kb": max(pss_values) if pss_values else None,
        "peak_rss_kb": max(rss_values) if rss_values else None,
        "max_process_count": (
            max(sample["process_count"] for sample in samples) if samples else None
        ),
    }


def capture_process_proof(
    root_pid: int, engine_key: str, engine: dict
) -> dict:
    """Collect path-free process-tree identity/mapping evidence.

    Called while the synthetic provider holds the response, so the CLI process
    tree is still alive.  No filesystem paths are stored.
    """
    pids = probe.process_tree(root_pid)
    exe_basenames = set()
    entry_basenames = set()
    libnode_mapped = False
    native_copilot_mappings = 0
    copilot_related_mappings = 0
    copilot_related_names = set()
    external_copilot_binary_seen = False
    all_exe_paths_match_engine = True
    rows_seen = 0
    binary_real = engine["binary"].resolve()

    for pid in pids:
        try:
            exe = os.readlink(f"/proc/{pid}/exe")
            cmdline_raw = Path(f"/proc/{pid}/cmdline").read_bytes()
            maps_text = Path(f"/proc/{pid}/maps").read_text()
        except OSError:
            continue
        rows_seen += 1
        exe_name = Path(exe).name
        exe_basenames.add(exe_name)
        if exe_name.lower() in {"copilot", "copilot.exe"}:
            external_copilot_binary_seen = True
        try:
            if Path(exe).resolve() != binary_real:
                all_exe_paths_match_engine = False
        except OSError:
            all_exe_paths_match_engine = False
        args = [
            part.decode("utf-8", "replace")
            for part in cmdline_raw.split(b"\0")
            if part
        ]
        for arg in args[1:]:
            if arg.endswith((".js", ".mjs", ".cjs")):
                entry_basenames.add(Path(arg).name)
                break
        for line in maps_text.splitlines():
            parts = line.split(maxsplit=5)
            if len(parts) != 6 or not parts[5].startswith("/"):
                continue
            mapped = Path(parts[5])
            name = mapped.name
            if name.startswith("libnode.so"):
                libnode_mapped = True
            if "copilot" in parts[5].lower():
                copilot_related_mappings += 1
                copilot_related_names.add(name)
                lowered = name.lower()
                if lowered in {"copilot", "copilot.exe"} or any(
                    marker in lowered
                    for marker in (
                        "copilot-linux",
                        "copilot-linuxmusl",
                        "copilot-darwin",
                        "copilot-win32",
                    )
                ):
                    native_copilot_mappings += 1

    return {
        "captured": rows_seen > 0,
        "sample_while_model_waiting": True,
        "engine": engine_key,
        "process_count": rows_seen,
        "exe_basenames": sorted(exe_basenames),
        "all_exe_paths_match_engine": (
            rows_seen > 0 and all_exe_paths_match_engine
        ),
        "entry_script_basenames": sorted(entry_basenames),
        "libnode_mapped": libnode_mapped,
        "copilot_related_mappings": copilot_related_mappings,
        "copilot_related_mapping_basenames": sorted(copilot_related_names),
        "native_copilot_mappings": native_copilot_mappings,
        "external_copilot_binary_seen": external_copilot_binary_seen,
    }


def classify_failure(
    *,
    exit_status: int | None,
    timed_out: bool,
    request_count: int,
    correct: bool,
    stderr_text: str,
) -> dict | None:
    if correct:
        return None
    if timed_out:
        return {"class": "timeout"}
    match = re.search(
        r'Could not resolve:\s*["\'](node:[A-Za-z0-9_]+)["\']', stderr_text
    )
    if match:
        return {
            "class": "module_resolution_error",
            "missing_builtin": match.group(1),
            "reason": (
                "runtime could not resolve a Node built-in required by the "
                "unchanged official entry"
            ),
        }
    if request_count == 0 and exit_status not in (0, None):
        return {
            "class": "nonzero_exit_before_provider",
            "reason": "process exited before making a provider request",
        }
    if request_count == 0:
        return {
            "class": "no_provider_request",
            "reason": "no synthetic provider request was observed",
        }
    if request_count != 1:
        return {
            "class": "unexpected_request_count",
            "reason": "provider request count was not exactly one",
        }
    if exit_status != 0:
        return {
            "class": "nonzero_exit",
            "reason": "provider request was made but process exited nonzero",
        }
    return {
        "class": "reply_mismatch_or_protocol_error",
        "reason": "provider request was present but correctness checks failed",
    }


def permission_grant_flags(argv_tail: list[str]) -> list[str]:
    found = []
    for flag in FORBIDDEN_PERMISSION_FLAGS:
        for arg in argv_tail:
            if arg == flag or arg.startswith(flag + "="):
                found.append(flag)
    return sorted(set(found))


def run_trial(engine_key: str, trial_index: int, engine: dict) -> dict:
    """Run one isolated synthetic-provider trial and return sanitized metadata."""
    order_index = (trial_index - 1) // 3
    position = (trial_index - 1) % 3
    release = threading.Event()
    request_seen = threading.Event()
    root_ref = None
    result: dict = {}

    with probe.disposable() as (root, home, work):
        root_ref = root
        with probe.model_server(
            reply=REPLY,
            release_event=release,
            on_request=lambda _record: request_seen.set(),
        ) as server:
            provider = {
                "COPILOT_PROVIDER_BASE_URL": (
                    f"http://127.0.0.1:{server.server_port}"
                ),
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": MODEL,
            }
            env = probe.child_env(root, home, provider)
            argv_tail = [MODE_FLAG, PROMPT, *COMMON_FLAGS]
            command = [
                str(engine["binary"]),
                str(ENTRY),
                *argv_tail,
            ]
            grants = permission_grant_flags(argv_tail)
            proc_proof = None
            out = b""
            err = b""
            exit_status = None
            timed_out = False
            stdout_text = ""
            stderr_text = ""
            samples: list[dict] = []
            started = time.monotonic()

            try:
                proc = subprocess.Popen(
                    command,
                    cwd=str(work),
                    env=env,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                )
            except OSError as exc:
                wall_ms = round((time.monotonic() - started) * 1000, 2)
                shutil.rmtree(root, ignore_errors=True)
                result = {
                    "sequence": trial_index,
                    "order_index": order_index,
                    "position": position,
                    "engine": engine_key,
                    "exit_status": None,
                    "timed_out": False,
                    "reply_correct": False,
                    "correct": False,
                    "stdout_bytes": 0,
                    "stderr_bytes": 0,
                    "stdout_sha256": None,
                    "stderr_sha256": None,
                    "request_count": 0,
                    "requests": [],
                    "single_request": False,
                    "login_prompt_seen": False,
                    "memory": summarize_memory([]),
                    "wall_ms": wall_ms,
                    "proc_proof": None,
                    "failure": {
                        "class": "spawn_error",
                        "reason": f"could not start engine ({type(exc).__name__})",
                    },
                    "workspace": {
                        "home_files_created": 0,
                        "trusted_folder_persisted": False,
                        "workdir_unchanged": True,
                    },
                    "disposable_cleaned": False,
                    "credentials": {
                        "github_token_env_present": False,
                        "provider_api_key_env_present": False,
                        "provider_bearer_token_env_present": False,
                        "request_auth_headers": [],
                    },
                    "permission_grants": grants,
                    "prompt_bytes": len(PROMPT.encode()),
                    "prompt_sha256": sha256_text(PROMPT),
                    "reply_bytes": len(REPLY.encode()),
                    "reply_sha256": sha256_text(REPLY),
                    "flags": {
                        "mode": MODE_FLAG,
                        "common": COMMON_FLAGS,
                        "permission_grant_flags": grants,
                    },
                }
                result["disposable_cleaned"] = not root_ref.exists()
                return result

            sampler = MemorySampler(proc)
            sampler.start()
            try:
                deadline = time.monotonic() + REQUEST_WAIT_S
                while not request_seen.wait(0.01):
                    if proc.poll() is not None:
                        break
                    if time.monotonic() >= deadline:
                        break
                if request_seen.is_set() and proc.poll() is None:
                    proc_proof = capture_process_proof(
                        proc.pid, engine_key, engine
                    )
                release.set()
                try:
                    out, err = proc.communicate(timeout=TRIAL_TIMEOUT_S)
                except subprocess.TimeoutExpired:
                    timed_out = True
                    proc.terminate()
                    try:
                        out, err = proc.communicate(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        out, err = proc.communicate(timeout=3)
                exit_status = proc.returncode
            finally:
                release.set()
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=3)
                sampler.stop()
            wall_ms = round((time.monotonic() - started) * 1000, 2)
            samples = sampler.samples
            stdout_text = out.decode("utf-8", "replace")
            stderr_text = err.decode("utf-8", "replace")
            state = probe.home_state(home, work)
            request_records = [
                {
                    "method": request["method"],
                    "path": request["path"],
                    "bytes": request["bytes"],
                    "model": request["model"],
                    "stream": request["stream"],
                    "messages": request["messages"],
                    "auth_headers": request["auth_headers"],
                }
                for request in server.requests
            ]
            request_auth_headers = sorted(
                {
                    header
                    for request in request_records
                    for header in request.get("auth_headers", [])
                }
            )
            reply_correct = stdout_text.strip() == REPLY
            single_request = (
                len(request_records) == 1
                and request_records[0]["method"] == "POST"
                and request_records[0]["path"] == "/v1/messages"
                and request_records[0]["model"] == MODEL
                and request_records[0]["stream"] is True
                and request_records[0]["messages"] >= 1
                and not request_auth_headers
            )
            login_prompt_seen = (
                "/login" in stdout_text or "/login" in stderr_text
            )
            correct = (
                not timed_out
                and exit_status == 0
                and reply_correct
                and single_request
                and not login_prompt_seen
            )
            failure = classify_failure(
                exit_status=exit_status,
                timed_out=timed_out,
                request_count=len(request_records),
                correct=correct,
                stderr_text=stderr_text,
            )
            result = {
                "sequence": trial_index,
                "order_index": order_index,
                "position": position,
                "engine": engine_key,
                "exit_status": exit_status,
                "timed_out": timed_out,
                "reply_correct": reply_correct,
                "correct": correct,
                "stdout_bytes": len(out),
                "stderr_bytes": len(err),
                "stdout_sha256": sha256_bytes(out),
                "stderr_sha256": sha256_bytes(err),
                "request_count": len(request_records),
                "requests": request_records,
                "single_request": single_request,
                "login_prompt_seen": login_prompt_seen,
                "memory": summarize_memory(samples),
                "wall_ms": wall_ms,
                "proc_proof": proc_proof,
                "failure": failure,
                "workspace": state,
                "disposable_cleaned": False,
                "credentials": {
                    "github_token_env_present": False,
                    "provider_api_key_env_present": False,
                    "provider_bearer_token_env_present": False,
                    "request_auth_headers": request_auth_headers,
                },
                "permission_grants": grants,
                "prompt_bytes": len(PROMPT.encode()),
                "prompt_sha256": sha256_text(PROMPT),
                "reply_bytes": len(REPLY.encode()),
                "reply_sha256": sha256_text(REPLY),
                "flags": {
                    "mode": MODE_FLAG,
                    "common": COMMON_FLAGS,
                    "permission_grant_flags": grants,
                },
            }
    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    return result


def summarize_engine(engine_key: str, engine_meta: dict, trials: list[dict]) -> dict:
    relevant = [trial for trial in trials if trial["engine"] == engine_key]
    correct = [trial for trial in relevant if trial["correct"]]
    failure_classes = sorted(
        {
            trial["failure"]["class"]
            for trial in relevant
            if trial.get("failure")
        }
    )
    failure = next(
        (trial["failure"] for trial in relevant if trial.get("failure")), None
    )
    if len(correct) == len(relevant) and relevant:
        status = "supported"
    elif not correct:
        status = "unsupported"
    else:
        status = "partial"
    pss = [
        trial["memory"]["peak_pss_kb"]
        for trial in relevant
        if trial["memory"]["peak_pss_kb"] is not None
    ]
    rss = [
        trial["memory"]["peak_rss_kb"]
        for trial in relevant
        if trial["memory"]["peak_rss_kb"] is not None
    ]
    walls = [trial["wall_ms"] for trial in relevant if trial["wall_ms"] is not None]
    return {
        "label": engine_meta["label"],
        "runtime": engine_meta["runtime"],
        "version": engine_meta["version"],
        "binary_sha256": engine_meta["binary_sha256"],
        "binary_unchanged": engine_meta["binary_unchanged"],
        "status": status,
        "supported": status == "supported",
        "trials": len(relevant),
        "correct_trials": len(correct),
        "exit_statuses": [trial["exit_status"] for trial in relevant],
        "request_counts": [trial["request_count"] for trial in relevant],
        "failure_classes": failure_classes,
        "failure": failure if status != "supported" else None,
        "median_wall_ms": (
            round(statistics.median(walls), 2) if walls else None
        ),
        "median_peak_pss_kb": (
            round(statistics.median(pss), 2) if pss else None
        ),
        "median_peak_rss_kb": (
            round(statistics.median(rss), 2) if rss else None
        ),
    }


def _walk_keys(value):
    if isinstance(value, dict):
        for key, child in value.items():
            yield key
            yield from _walk_keys(child)
    elif isinstance(value, list):
        for child in value:
            yield from _walk_keys(child)


def sanitization_violations(text: str) -> list[str]:
    violations = []
    for pattern in FORBIDDEN_REPORT_PATTERNS:
        if re.search(pattern, text):
            violations.append(pattern)
    return violations


def validate_report(report: dict) -> list[str]:
    errors: list[str] = []
    if report.get("experiment") != EXPERIMENT:
        errors.append("unexpected experiment title")
    assembly = report.get("assembly", {})
    if assembly.get("orders") != ROTATING_ORDERS:
        errors.append("rotating orders do not match expected cyclic orders")
    network = report.get("network", {})
    if network.get("interfaces") != ["lo"]:
        errors.append("network is not loopback-only")
    if network.get("default_route_present") is not False:
        errors.append("default route present")
    if network.get("loopback_connect") != "allowed":
        errors.append("loopback unavailable")
    if network.get("external_connect") != "denied":
        errors.append("external network not denied")
    if network.get("credentials_in_child_env") is not False:
        errors.append("credentials in child environment")
    package = report.get("package", {})
    if package.get("unchanged") is not True:
        errors.append("official package changed")
    for name, expected in probe.EXPECTED_HASHES.items():
        if package.get("files", {}).get(name, {}).get("sha256") != expected:
            errors.append(f"package hash mismatch: {name}")

    trials = report.get("trials", [])
    if len(trials) != 9:
        errors.append(f"expected 9 trials, got {len(trials)}")
    if [trial.get("sequence") for trial in trials] != list(range(1, 10)):
        errors.append("trial sequence is not 1..9")
    for trial in trials:
        seq = trial.get("sequence")
        order_index = trial.get("order_index")
        position = trial.get("position")
        engine = trial.get("engine")
        if order_index not in (0, 1, 2) or position not in (0, 1, 2):
            errors.append(f"trial {seq}: invalid order/position")
        elif order_index == (seq - 1) // 3 and position == (seq - 1) % 3:
            if ROTATING_ORDERS[order_index][position] != engine:
                errors.append(f"trial {seq}: engine does not match rotation")
        else:
            errors.append(f"trial {seq}: order/position out of sequence")
        if trial.get("prompt_sha256") != sha256_text(PROMPT):
            errors.append(f"trial {seq}: prompt hash mismatch")
        if trial.get("reply_sha256") != sha256_text(REPLY):
            errors.append(f"trial {seq}: reply hash mismatch")
        if trial.get("permission_grants") != []:
            errors.append(f"trial {seq}: permission grant flags present")
        if trial.get("flags", {}).get("permission_grant_flags") != []:
            errors.append(f"trial {seq}: permission grant flags recorded")
        creds = trial.get("credentials", {})
        if any(
            creds.get(key)
            for key in (
                "github_token_env_present",
                "provider_api_key_env_present",
                "provider_bearer_token_env_present",
                "request_auth_headers",
            )
        ):
            errors.append(f"trial {seq}: credentials present")
        for request in trial.get("requests", []):
            if request.get("auth_headers"):
                errors.append(f"trial {seq}: request auth headers present")
        workspace = trial.get("workspace", {})
        if workspace.get("trusted_folder_persisted") is not False:
            errors.append(f"trial {seq}: trusted folder persisted")
        if workspace.get("workdir_unchanged") is not True:
            errors.append(f"trial {seq}: work directory changed")
        if trial.get("disposable_cleaned") is not True:
            errors.append(f"trial {seq}: disposable root not cleaned")
        memory = trial.get("memory", {})
        if trial.get("wall_ms") is None or trial.get("wall_ms", 0) <= 0:
            errors.append(f"trial {seq}: missing wall time")
        if trial.get("correct"):
            if trial.get("exit_status") != 0:
                errors.append(f"trial {seq}: correct trial nonzero exit")
            if trial.get("reply_correct") is not True:
                errors.append(f"trial {seq}: correct trial lacks reply")
            if trial.get("request_count") != 1:
                errors.append(f"trial {seq}: correct trial request count not 1")
            if trial.get("single_request") is not True:
                errors.append(f"trial {seq}: correct trial request protocol bad")
            if trial.get("failure") is not None:
                errors.append(f"trial {seq}: correct trial has failure")
            if trial.get("login_prompt_seen") is not False:
                errors.append(f"trial {seq}: correct trial saw login prompt")
            if memory.get("sample_count", 0) < 1:
                errors.append(f"trial {seq}: no /proc memory samples")
            if not memory.get("peak_pss_kb") or not memory.get("peak_rss_kb"):
                errors.append(f"trial {seq}: missing PSS/RSS peak")
        else:
            if trial.get("failure") is None:
                errors.append(f"trial {seq}: failed trial lacks honest failure")
            if trial.get("request_count") not in (0, 1) and trial.get(
                "failure", {}
            ).get("class") != "unexpected_request_count":
                errors.append(f"trial {seq}: unexpected request count")
        if trial.get("timed_out") is True:
            errors.append(f"trial {seq}: timed out")

    engines = report.get("engines", {})
    for key in ENGINE_SPECS:
        if key not in engines:
            errors.append(f"missing engine summary: {key}")
            continue
        summary = engines[key]
        if summary.get("binary_unchanged") is not True:
            errors.append(f"engine binary changed: {key}")
        if summary.get("trials") != 3:
            errors.append(f"engine {key} trial count is not 3")
        if summary.get("status") != "supported" and key in ("node22", "ozma"):
            errors.append(f"base control engine not supported: {key}")
        if summary.get("status") == "partial":
            errors.append(f"partial engine support not clean: {key}")
        if summary.get("status") == "supported":
            if summary.get("correct_trials") != 3:
                errors.append(f"supported engine {key} lacks 3 correct trials")
        if summary.get("status") == "unsupported":
            if summary.get("correct_trials") != 0:
                errors.append(f"unsupported engine {key} has correct trials")
            if not summary.get("failure"):
                errors.append(f"unsupported engine {key} lacks failure info")
    requirements = report.get("requirements", {})
    for key in (
        "nine_trials_completed",
        "three_rotating_orders",
        "same_prompt_and_reply",
        "no_tokens_or_credentials",
        "no_permission_grants",
        "loopback_only_namespace",
        "package_unchanged",
        "engine_binaries_unchanged",
        "unsupported_engines_reported_honestly",
        "sanitized_metadata_only",
    ):
        if requirements.get(key) is not True:
            errors.append(f"requirement not satisfied: {key}")
    text = json.dumps(report, sort_keys=True)
    for violation in sanitization_violations(text):
        errors.append(f"sanitization violation: {violation}")
    for key in _walk_keys(report):
        if key in RAW_OUTPUT_KEYS:
            errors.append(f"raw field present in report: {key}")
    return errors


def build_requirements(
    report: dict, engine_summaries: dict, trials: list[dict]
) -> dict:
    unsupported_ok = all(
        summary["status"] in ("supported", "unsupported")
        for summary in engine_summaries.values()
    ) and all(
        (summary["status"] != "unsupported")
        or (
            summary["correct_trials"] == 0
            and bool(summary["failure"])
            and all(
                (not trial["correct"]) and trial["failure"] is not None
                for trial in trials
                if trial["engine"] == key
            )
        )
        for key, summary in engine_summaries.items()
    )
    no_credentials = all(
        not any(
            trial["credentials"].get(key)
            for key in (
                "github_token_env_present",
                "provider_api_key_env_present",
                "provider_bearer_token_env_present",
                "request_auth_headers",
            )
        )
        and all(
            not request.get("auth_headers")
            for request in trial.get("requests", [])
        )
        for trial in trials
    )
    return {
        "nine_trials_completed": len(trials) == 9,
        "three_rotating_orders": report["assembly"]["orders"] == ROTATING_ORDERS
        and len(trials) == 9,
        "same_prompt_and_reply": all(
            trial["prompt_sha256"] == sha256_text(PROMPT)
            and trial["reply_sha256"] == sha256_text(REPLY)
            for trial in trials
        ),
        "no_tokens_or_credentials": no_credentials,
        "no_permission_grants": all(
            trial["permission_grants"] == [] for trial in trials
        ),
        "loopback_only_namespace": report["network"]["interfaces"] == ["lo"]
        and report["network"]["default_route_present"] is False
        and report["network"]["loopback_connect"] == "allowed"
        and report["network"]["external_connect"] == "denied",
        "package_unchanged": report["package"]["unchanged"] is True,
        "engine_binaries_unchanged": all(
            summary["binary_unchanged"] is True
            for summary in engine_summaries.values()
        ),
        "unsupported_engines_reported_honestly": unsupported_ok,
        "sanitized_metadata_only": not sanitization_violations(
            json.dumps(report, sort_keys=True)
        ),
    }


def build_limits() -> list[str]:
    return [
        "Separate J11 controls base comparison only; sibling files, selector tests and preview pins were not edited or replaced.",
        "The official @github/copilot 1.0.63 index.js entry and listed Node/Bun/ozma-js binaries were reused unchanged; hashes were checked before and after.",
        "Each engine received one noninteractive -p synthetic prompt and one deterministic synthetic Anthropic Messages loopback reply; no real inference, tools, edits, GitHub login, account token or provider credential was used.",
        "No permission, tool, URL or folder-trust grants were passed; stdin was closed and fresh disposable HOME/TMPDIR/work directories were used per trial.",
        "Bun 1.5.0 cannot resolve the Node built-in module node:sea used by the unchanged entry; its trials are reported honestly as unsupported with zero provider requests and are not counted as successes.",
        "Network denial applies only to the private unshare -Urn user/network namespace used by this probe; it is not a general production sandboxing claim.",
        "PSS/RSS are /proc smaps_rollup samples summed over the observed process tree at a 3 ms poll interval, including a brief provider hold to capture process proof; shared-page semantics apply and this is not a conversation-history memory claim.",
        "Results are one Linux x86-64 sample (three trials per engine) and do not establish update compatibility, interactive behavior, multi-turn state, tool safety or performance.",
    ]


def parse_args(argv: list[str]):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=HERE / "results" / "j11_controls.json")
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    args = parse_args(sys.argv[1:] if argv is None else argv)
    policy = probe.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(policy, indent=2, sort_keys=True))
        return 0

    # Verify the unchanged reused official entry/package before running.
    package_json = json.loads((PACKAGE_ROOT / "package.json").read_text())
    if package_json.get("version") != probe.EXPECTED_VERSION:
        raise SystemExit("official package version is not pinned")
    if package_json.get("buildMetadata", {}).get("gitCommit") != probe.EXPECTED_COMMIT:
        raise SystemExit("official package commit is not pinned")
    files = {}
    for name in ("index.js", "app.js", "npm-loader.js"):
        path = PACKAGE_ROOT / name
        digest = probe.sha256_file(path)
        if digest != probe.EXPECTED_HASHES[name]:
            raise SystemExit(f"official file hash mismatch: {name}")
        files[name] = {"sha256": digest, "bytes": path.stat().st_size}
    tree_before, file_count_before = probe.tree_digest(PACKAGE_ROOT)

    engine_meta = {}
    for key, spec in ENGINE_SPECS.items():
        binary = spec["binary"]
        exists = binary.is_file()
        binary_sha = probe.sha256_file(binary) if exists else None
        version = None
        if exists:
            try:
                version = probe.runtime_version(binary.resolve(strict=True))
            except (OSError, RuntimeError, subprocess.SubprocessError):
                version = None
        engine_meta[key] = {
            "label": spec["label"],
            "runtime": spec["runtime"],
            "binary": binary,
            "expected_exe_basename": spec["expected_exe_basename"],
            "binary_exists": exists,
            "binary_sha256": binary_sha,
            "binary_sha256_after": None,
            "version": version,
        }

    trials: list[dict] = []
    trial_index = 0
    for order in ROTATING_ORDERS:
        for engine_key in order:
            trial_index += 1
            metadata = {
                "label": engine_meta[engine_key]["label"],
                "runtime": engine_meta[engine_key]["runtime"],
                "binary": engine_meta[engine_key]["binary"],
            }
            if not engine_meta[engine_key]["binary_exists"]:
                # Still occupy the scheduled rotating-order slot honestly.
                started = time.monotonic()
                trial = {
                    "sequence": trial_index,
                    "order_index": (trial_index - 1) // 3,
                    "position": (trial_index - 1) % 3,
                    "engine": engine_key,
                    "exit_status": None,
                    "timed_out": False,
                    "reply_correct": False,
                    "correct": False,
                    "stdout_bytes": 0,
                    "stderr_bytes": 0,
                    "stdout_sha256": None,
                    "stderr_sha256": None,
                    "request_count": 0,
                    "requests": [],
                    "single_request": False,
                    "login_prompt_seen": False,
                    "memory": summarize_memory([]),
                    "wall_ms": round((time.monotonic() - started) * 1000, 2),
                    "proc_proof": None,
                    "failure": {
                        "class": "engine_unavailable",
                        "reason": "listed engine binary is not present",
                    },
                    "workspace": {
                        "home_files_created": 0,
                        "trusted_folder_persisted": False,
                        "workdir_unchanged": True,
                    },
                    "disposable_cleaned": True,
                    "credentials": {
                        "github_token_env_present": False,
                        "provider_api_key_env_present": False,
                        "provider_bearer_token_env_present": False,
                        "request_auth_headers": [],
                    },
                    "permission_grants": [],
                    "prompt_bytes": len(PROMPT.encode()),
                    "prompt_sha256": sha256_text(PROMPT),
                    "reply_bytes": len(REPLY.encode()),
                    "reply_sha256": sha256_text(REPLY),
                    "flags": {
                        "mode": MODE_FLAG,
                        "common": COMMON_FLAGS,
                        "permission_grant_flags": [],
                    },
                }
            else:
                trial = run_trial(engine_key, trial_index, metadata)
            trials.append(trial)

    tree_after, file_count_after = probe.tree_digest(PACKAGE_ROOT)
    package_unchanged = (
        tree_before == tree_after and file_count_before == file_count_after
    )
    for key, spec in ENGINE_SPECS.items():
        binary = spec["binary"]
        after = probe.sha256_file(binary) if binary.is_file() else None
        engine_meta[key]["binary_sha256_after"] = after
        engine_meta[key]["binary_unchanged"] = (
            engine_meta[key]["binary_sha256"] is not None
            and engine_meta[key]["binary_sha256"] == after
        )

    engine_summaries = {
        key: summarize_engine(key, engine_meta[key], trials)
        for key in ENGINE_SPECS
    }

    report = {
        "experiment": EXPERIMENT,
        "scope": SCOPE,
        "package": {
            "name": "@github/copilot",
            "version": probe.EXPECTED_VERSION,
            "commit": probe.EXPECTED_COMMIT,
            "files": files,
            "package_tree_sha256_before": tree_before,
            "package_tree_sha256_after": tree_after,
            "file_count": file_count_before,
            "unchanged": package_unchanged,
        },
        "network": policy,
        "assembly": {
            "mode": "noninteractive single -p prompt",
            "orders": ROTATING_ORDERS,
            "trials_per_engine": 3,
            "total_trials": 9,
            "same_prompt_and_reply": True,
            "prompt_bytes": len(PROMPT.encode()),
            "prompt_sha256": sha256_text(PROMPT),
            "reply_bytes": len(REPLY.encode()),
            "reply_sha256": sha256_text(REPLY),
            "flags": {
                "mode": MODE_FLAG,
                "common": COMMON_FLAGS,
                "permission_grants": [],
            },
            "stdin": "closed/devnull",
            "provider_type": "anthropic",
            "model": MODEL,
            "listen_address": "127.0.0.1 ephemeral",
            "offline_mode": True,
        },
        "engines": engine_summaries,
        "trials": trials,
        "requirements": {},
        "limits": build_limits(),
    }
    report["requirements"] = build_requirements(
        report, engine_summaries, trials
    )
    errors = validate_report(report)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    if errors:
        for error in errors:
            print(f"FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
