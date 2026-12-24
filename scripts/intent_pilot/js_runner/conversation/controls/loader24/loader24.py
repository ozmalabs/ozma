#!/usr/bin/env python3
"""Original npm-loader.js provider controls through the Node 24 host selector.

Separate experiment under conversation/controls/loader24/ only. It reuses
the unchanged session/newer/probe.py helpers (resolved from this file's
location) and runs the unchanged official @github/copilot 1.0.63
npm-loader.js entry under the embedded Node 24 host through the new profile
selector:

  /tmp/opencode/ozma-engine24/cargo-target/release/ozma-js
  ../profile/target/release/ozma-chat-run

Four balanced Williams order-4 blocks (16 trials, four trials per arm) compare:

  --disable
  dispatch (no selector flags)
  --disable --low-memory
  --low-memory (dispatch + size policy)

Every trial gets the same single noninteractive -p prompt, the same selector
--stats option as conversation/check_loader.py, and one deterministic synthetic
Anthropic Messages loopback reply.  Attribution stacks / observer preload and
NODE_OPTIONS are never enabled; only numeric OZMA_JS_STATS lines are parsed.
Trials run inside unshare -Urn loopback-only namespaces with fresh disposable
homes/work directories, no credentials, no login and no tool/folder grants.

The report records exit, exact identical response, provider request counts,
selector/stats markers, process-tree PSS/RSS peak samples, wall time and
sanitized process proof.  It discloses that trials ran sequentially on a
shared host without CPU/memory isolation.  Only metadata and hashes are
written; prompt/reply contents, raw output, credentials and paths are omitted.
"""

from __future__ import annotations

import argparse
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

# Prevent writes to sibling __pycache__ when importing probe.py.
sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
CONTROLS_DIR = HERE.parent
CONVERSATION_DIR = CONTROLS_DIR.parent
JS_RUNNER = CONVERSATION_DIR.parent
PROBE_DIR = JS_RUNNER / "session" / "newer"
if str(PROBE_DIR) not in sys.path:
    sys.path.insert(0, str(PROBE_DIR))
import probe  # noqa: E402

EXPERIMENT = "Original npm-loader.js Node 24 selector provider controls"
SCOPE = (
    "Separate experiment only under controls/loader24; reuses unchanged "
    "session/newer/probe.py, unchanged official npm-loader.js, the embedded "
    "Node 24 host and the profile selector. Prior control reports and sibling "
    "files are not edited."
)

DEFAULT_HOST = Path(
    "/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js"
)
DEFAULT_SELECTOR = (
    CONVERSATION_DIR / "profile" / "target" / "release" / "ozma-chat-run"
)
DEFAULT_PRELOAD = JS_RUNNER / "dispatch" / "preload.cjs"
DEFAULT_ADDON = (
    JS_RUNNER / "dispatch" / "target" / "release" / "libozma_dispatch.so"
)
PACKAGE_ROOT = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
LOADER = PACKAGE_ROOT / "npm-loader.js"
ACCEPTANCE = CONVERSATION_DIR / "acceptance.json"

MODEL = probe.MODEL
PROMPT = "Reply with the local loader24 control marker"
REPLY = "LOADER24_RESULT_9K3"
EXPECTED_STDOUT = (REPLY + "\n\n").encode("utf-8")
MODE_FLAG = "-p"
COMMON_APP_FLAGS = [
    "--disable-builtin-mcps",
    "--no-auto-update",
    "--model",
    MODEL,
]

ARM_SPECS = {
    "disabled": {
        "label": "--disable",
        "flags": ["--disable"],
        "expect_selected": False,
        "expect_reason": "disabled",
        "expect_stats": False,
        "expect_addon": False,
        "expect_low_memory": False,
    },
    "dispatch": {
        "label": "dispatch",
        "flags": [],
        "expect_selected": True,
        "expect_reason": "selected",
        "expect_stats": True,
        "expect_addon": True,
        "expect_low_memory": False,
    },
    "disabled_low_memory": {
        "label": "--disable --low-memory",
        "flags": ["--disable", "--low-memory"],
        "expect_selected": False,
        "expect_reason": "disabled",
        "expect_stats": False,
        "expect_addon": False,
        "expect_low_memory": True,
    },
    "dispatch_low_memory": {
        "label": "--low-memory",
        "flags": ["--low-memory"],
        "expect_selected": True,
        "expect_reason": "selected",
        "expect_stats": True,
        "expect_addon": True,
        "expect_low_memory": True,
    },
}
ARM_ORDER = [
    "disabled",
    "dispatch",
    "disabled_low_memory",
    "dispatch_low_memory",
]

# Williams balanced Latin square, order 4: each arm appears once per position
# and each ordered adjacent pair is balanced across four blocks (16 trials).
LATIN_ORDERS = [
    ("disabled", "dispatch", "dispatch_low_memory", "disabled_low_memory"),
    ("dispatch", "disabled_low_memory", "disabled", "dispatch_low_memory"),
    ("disabled_low_memory", "dispatch_low_memory", "dispatch", "disabled"),
    ("dispatch_low_memory", "disabled", "disabled_low_memory", "dispatch"),
]
BLOCKS = 4
TRIALS_PER_ARM = 4
TOTAL_TRIALS = BLOCKS * len(ARM_ORDER)

SELECTION_PREFIX = b"OZMA_JS_SELECTION "
STATS_PREFIX = b"OZMA_JS_STATS "
OBSERVER_STATS_PREFIX = b"OZMA_JS_OBSERVER_STATS "
STATS_KEYS = {"native_calls", "fallback_calls", "peak_scratch_bytes"}
MAX_SCRATCH_BYTES = 8194
ATTRIBUTION_STATS_KEYS = {
    "direct_entry_calls",
    "direct_basename_calls",
    "direct_dirname_calls",
    "immediate_app_js_calls",
    "immediate_index_js_calls",
}
PERMISSION_FLAGS = {
    "--allow-all",
    "--allow-all-paths",
    "--allow-all-tools",
    "--allow-all-urls",
    "--allow-tool",
    "--allow-url",
    "--yolo",
    "--autopilot",
    "--approve",
    "--approve-tools",
    "--remember-folder",
    "--trust-folder",
}
CREDENTIAL_ENV_KEYS = (
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
)
EXPECTED_CHILD_ENV_KEYS = {
    "HOME",
    "TMPDIR",
    "PATH",
    "LANG",
    "TERM",
    "COPILOT_AUTO_UPDATE",
    "COPILOT_OFFLINE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "COPILOT_PROVIDER_BASE_URL",
    "COPILOT_PROVIDER_TYPE",
    "COPILOT_MODEL",
}
FORBIDDEN_CHILD_ENV_KEYS = {
    "NODE_OPTIONS",
    "NODE_PATH",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "OZMA_JS_ATTRIBUTION",
    "OZMA_JS_STATS",
}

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
    r"\bNODE_OPTIONS=",
    re.escape(PROMPT),
    re.escape(REPLY),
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
    return probe.sha256_bytes(data)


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


def is_permission_flag(arg: str) -> bool:
    return arg in PERMISSION_FLAGS or any(
        arg.startswith(flag + "=") for flag in PERMISSION_FLAGS
    )


def permission_flags_in(args: list[str]) -> list[str]:
    return sorted(
        {
            flag
            for flag in PERMISSION_FLAGS
            if any(arg == flag or arg.startswith(flag + "=") for arg in args)
        }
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
    """Poll /proc PSS/RSS for the entire process tree until process exit."""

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


def child_env_report(env: dict[str, str]) -> dict:
    keys = set(env)
    forbidden = sorted(
        key
        for key in keys
        if key in FORBIDDEN_CHILD_ENV_KEYS
        or key.startswith("OZMA_JS_")
        or key.lower().startswith("npm_config_")
    )
    credentials = sorted(key for key in keys if key in CREDENTIAL_ENV_KEYS)
    return {
        "expected_keys_only": keys == EXPECTED_CHILD_ENV_KEYS,
        "forbidden_keys_present": forbidden,
        "credential_env_keys_present": credentials,
        "node_options_present": "NODE_OPTIONS" in keys,
        "attribution_env_present": "OZMA_JS_ATTRIBUTION" in keys,
        "ozma_js_env_keys_present": sorted(
            key for key in keys if key.startswith("OZMA_JS_")
        ),
        "proxies_loopback_closed": (
            env.get("HTTP_PROXY") == "http://127.0.0.1:1"
            and env.get("HTTPS_PROXY") == "http://127.0.0.1:1"
            and env.get("ALL_PROXY") == "http://127.0.0.1:1"
            and env.get("NO_PROXY") == "127.0.0.1,localhost"
        ),
        "clean": bool(
            keys == EXPECTED_CHILD_ENV_KEYS
            and not forbidden
            and not credentials
            and env.get("HTTP_PROXY") == "http://127.0.0.1:1"
            and env.get("HTTPS_PROXY") == "http://127.0.0.1:1"
            and env.get("ALL_PROXY") == "http://127.0.0.1:1"
            and env.get("NO_PROXY") == "127.0.0.1,localhost"
            and env.get("PATH") == "/usr/bin:/bin"
        ),
    }


def split_selector_markers(stderr: bytes) -> tuple[list, list, int, bytes, list[str]]:
    selections: list[dict] = []
    stats: list[dict] = []
    observer_stats_records = 0
    residual = bytearray()
    issues: list[str] = []
    for raw_line in stderr.splitlines(keepends=True):
        line = raw_line.rstrip(b"\r\n")
        if line.startswith(SELECTION_PREFIX):
            raw_json = line[len(SELECTION_PREFIX) :]
            try:
                obj = json.loads(raw_json.decode("utf-8"))
            except (UnicodeDecodeError, ValueError):
                issues.append("malformed selector marker")
                continue
            if not isinstance(obj, dict) or set(obj) != {"selected", "reason"}:
                issues.append("unexpected selector marker shape")
                continue
            if type(obj.get("selected")) is not bool or not isinstance(
                obj.get("reason"), str
            ):
                issues.append("invalid selector marker fields")
                continue
            selections.append(obj)
        elif line.startswith(STATS_PREFIX):
            raw_json = line[len(STATS_PREFIX) :]
            try:
                obj = json.loads(raw_json.decode("utf-8"))
            except (UnicodeDecodeError, ValueError):
                issues.append("malformed stats marker")
                continue
            if not isinstance(obj, dict):
                issues.append("stats marker is not an object")
                continue
            stats.append(obj)
        elif line.startswith(OBSERVER_STATS_PREFIX):
            observer_stats_records += 1
        else:
            residual.extend(raw_line)
    return selections, stats, observer_stats_records, bytes(residual), issues


def validate_stats_object(obj: object) -> list[str]:
    issues: list[str] = []
    if not isinstance(obj, dict):
        return ["stats marker is not an object"]
    if set(obj) != STATS_KEYS:
        issues.append("stats marker keys are not exactly the numeric contract")
    if any(key in obj for key in ATTRIBUTION_STATS_KEYS):
        issues.append("attribution fields present in stats marker")
    for key in sorted(STATS_KEYS):
        value = obj.get(key)
        if type(value) is not int:
            issues.append(f"stats field {key} is not an integer")
        elif value < 0:
            issues.append(f"stats field {key} is negative")
    peak = obj.get("peak_scratch_bytes")
    if type(peak) is int and peak > MAX_SCRATCH_BYTES:
        issues.append("peak_scratch_bytes exceeds dispatch scratch bound")
    return issues


def aggregate_stats(stats_lines: list[dict]) -> dict | None:
    if not stats_lines:
        return None
    return {
        "native_calls": sum(int(item["native_calls"]) for item in stats_lines),
        "fallback_calls": sum(int(item["fallback_calls"]) for item in stats_lines),
        "peak_scratch_bytes": max(
            int(item["peak_scratch_bytes"]) for item in stats_lines
        ),
    }


def capture_process_proof(
    root_pid: int,
    host: Path,
    addon: Path,
    preload: Path,
    loader: Path,
    arm_name: str,
) -> dict:
    spec = ARM_SPECS[arm_name]
    pids = probe.process_tree(root_pid)
    exe_basenames = set()
    entry_basenames = set()
    libnode_basenames = set()
    addon_mapped = False
    addon_names = set()
    preload_arg_present = False
    optimize_arg_present = False
    permission_flags: set[str] = set()
    external_copilot_binary_seen = False
    native_copilot_mappings = 0
    all_exe_paths_match_host = True
    rows_seen = 0
    proc_env_forbidden_keys: set[str] = set()
    proc_env_credentials: set[str] = set()

    host_path = str(host)
    addon_real = os.path.realpath(addon)
    preload_real = os.path.realpath(preload)
    loader_real = os.path.realpath(loader)

    for pid in pids:
        try:
            exe = os.readlink(f"/proc/{pid}/exe")
            cmdline_raw = Path(f"/proc/{pid}/cmdline").read_bytes()
            maps_text = Path(f"/proc/{pid}/maps").read_text()
            environ_raw = Path(f"/proc/{pid}/environ").read_bytes()
        except OSError:
            continue
        rows_seen += 1
        exe_name = Path(exe).name
        exe_basenames.add(exe_name)
        if exe_name.lower() in {"copilot", "copilot.exe"}:
            external_copilot_binary_seen = True
        try:
            if not os.path.samefile(f"/proc/{pid}/exe", host_path):
                all_exe_paths_match_host = False
        except OSError:
            all_exe_paths_match_host = False

        cmdline = [
            part.decode("utf-8", "replace")
            for part in cmdline_raw.split(b"\0")
            if part
        ]
        for index, arg in enumerate(cmdline):
            try:
                arg_real = os.path.realpath(arg) if arg.startswith("/") else arg
            except OSError:
                arg_real = arg
            if arg_real == loader_real or Path(arg).name == loader.name:
                entry_basenames.add(Path(arg).name)
            if is_permission_flag(arg):
                permission_flags.add(arg)
            if arg == "--optimize-for-size":
                optimize_arg_present = True
            if (
                arg == "--require"
                and index + 1 < len(cmdline)
                and os.path.realpath(cmdline[index + 1]) == preload_real
            ):
                preload_arg_present = True
            arg_base = Path(arg).name.lower()
            if arg.startswith("/") and (
                arg_base in {"copilot", "copilot.exe"}
                or "@github/copilot-" in arg
                or "/node_modules/.bin/copilot" in arg
            ):
                external_copilot_binary_seen = True

        for line in maps_text.splitlines():
            parts = line.split(maxsplit=5)
            if len(parts) != 6 or not parts[5].startswith("/"):
                continue
            mapped = parts[5].strip()
            if mapped.endswith(" (deleted)"):
                mapped = mapped[: -len(" (deleted)")]
            mapped_name = Path(mapped).name
            if mapped_name.startswith("libnode.so"):
                libnode_basenames.add(mapped_name)
            try:
                mapped_real = os.path.realpath(mapped)
            except OSError:
                mapped_real = mapped
            if mapped_real == addon_real or mapped_name == addon.name:
                addon_mapped = True
                addon_names.add(mapped_name)
            lowered = mapped_name.lower()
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
                external_copilot_binary_seen = True

        for entry in environ_raw.split(b"\0"):
            if b"=" not in entry:
                continue
            key = entry.split(b"=", 1)[0].decode("utf-8", "replace")
            if key in FORBIDDEN_CHILD_ENV_KEYS or key.startswith("OZMA_JS_"):
                if key in {
                    "NODE_OPTIONS",
                    "NODE_PATH",
                    "LD_PRELOAD",
                    "LD_LIBRARY_PATH",
                    "LD_AUDIT",
                    "OZMA_JS_ATTRIBUTION",
                }:
                    proc_env_forbidden_keys.add(key)
            if key in CREDENTIAL_ENV_KEYS:
                proc_env_credentials.add(key)

    return {
        "captured": rows_seen > 0,
        "sample_while_model_waiting": True,
        "process_count": rows_seen,
        "exe_basenames": sorted(exe_basenames),
        "all_exe_paths_match_host": rows_seen > 0 and all_exe_paths_match_host,
        "entry_script_basenames": sorted(entry_basenames),
        "libnode_basenames": sorted(libnode_basenames),
        "addon_mapped": addon_mapped,
        "addon_mapping_basenames": sorted(addon_names),
        "addon_mapping_matches_arm": addon_mapped is spec["expect_addon"],
        "preload_required_arg_present": preload_arg_present,
        "preload_argument_matches_arm": preload_arg_present
        is spec["expect_selected"],
        "optimize_for_size_arg_present": optimize_arg_present,
        "optimize_for_size_matches_arm": optimize_arg_present
        is spec["expect_low_memory"],
        "permission_grant_flags_in_cmdline": sorted(permission_flags),
        "native_copilot_mappings": native_copilot_mappings,
        "external_copilot_binary_seen": external_copilot_binary_seen,
        "proc_env_forbidden_keys_present": sorted(proc_env_forbidden_keys),
        "proc_env_credential_keys_present": sorted(proc_env_credentials),
        "proc_env_node_options_absent": "NODE_OPTIONS" not in proc_env_forbidden_keys,
        "proc_env_attribution_absent": "OZMA_JS_ATTRIBUTION"
        not in proc_env_forbidden_keys,
    }


def run_trial(
    sequence: int,
    block_index: int,
    position: int,
    arm_name: str,
    paths: dict[str, Path],
) -> dict:
    spec = ARM_SPECS[arm_name]
    release = threading.Event()
    request_seen = threading.Event()
    root_ref = None
    result: dict = {}

    with probe.disposable() as (root, home, work):
        root_ref = root
        home_initially_empty = not any(home.iterdir())
        work_initially_empty = not any(work.iterdir())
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
            env_report = child_env_report(env)
            argv_tail = [MODE_FLAG, PROMPT, *COMMON_APP_FLAGS]
            command = [
                str(paths["selector"]),
                "--host",
                str(paths["host"]),
                "--addon",
                str(paths["addon"]),
                "--preload",
                str(paths["preload"]),
                "--stats",
                *spec["flags"],
                str(paths["loader"]),
                *argv_tail,
            ]
            passed_permission_flags = sorted(
                {arg for arg in argv_tail if is_permission_flag(arg)}
            )
            proc_proof = None
            out = b""
            err = b""
            exit_status = None
            timed_out = False
            request_timed_out = False
            wall_ms = None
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
                shutil.rmtree(root, ignore_errors=True)
                result = {
                    "sequence": sequence,
                    "block_index": block_index,
                    "position": position,
                    "arm": arm_name,
                    "arm_label": spec["label"],
                    "selector_flags": spec["flags"],
                    "exit_status": None,
                    "timed_out": False,
                    "request_timed_out": False,
                    "request_count": 0,
                    "requests": [],
                    "single_request": False,
                    "reply_marker_count": 0,
                    "stdout_exact": False,
                    "reply_correct": False,
                    "stdout_bytes": 0,
                    "stderr_bytes": 0,
                    "stdout_sha256": None,
                    "stderr_sha256": None,
                    "stderr_residual_bytes": 0,
                    "stderr_residual_sha256": None,
                    "selection": None,
                    "selection_records": 0,
                    "stats_records": 0,
                    "stats": [],
                    "stats_totals": None,
                    "observer_stats_records": 0,
                    "marker_issues": ["spawn failure"],
                    "memory": summarize_memory([]),
                    "wall_ms": round((time.monotonic() - started) * 1000, 2),
                    "proc_proof": None,
                    "login_prompt_seen": False,
                    "log_markers": {
                        "offline_mode_logged": False,
                        "custom_provider_anthropic_logged": False,
                        "github_login_logged": False,
                    },
                    "permission_flags_passed": passed_permission_flags,
                    "permission_flags_in_cmdline": [],
                    "child_env": env_report,
                    "workspace": {
                        "home_initially_empty": home_initially_empty,
                        "work_initially_empty": work_initially_empty,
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
                    "prompt_bytes": len(PROMPT.encode()),
                    "prompt_sha256": sha256_text(PROMPT),
                    "reply_bytes": len(REPLY.encode()),
                    "reply_sha256": sha256_text(REPLY),
                    "expected_stdout_sha256": sha256_bytes(EXPECTED_STDOUT),
                    "issues": ["spawn_failure"],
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
                        request_timed_out = True
                        break
                if request_seen.is_set() and proc.poll() is None:
                    proc_proof = capture_process_proof(
                        proc.pid,
                        paths["host"],
                        paths["addon"],
                        paths["preload"],
                        paths["loader"],
                        arm_name,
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
                wall_ms = round((time.monotonic() - started) * 1000, 2)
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
                if wall_ms is None:
                    wall_ms = round((time.monotonic() - started) * 1000, 2)
            samples = sampler.samples
            stdout_text = out.decode("utf-8", "replace")
            stderr_text = err.decode("utf-8", "replace")
            log_text = ""
            for log_path in sorted(home.rglob("*.log")):
                try:
                    log_text += log_path.read_text(encoding="utf-8", errors="replace")
                except OSError:
                    pass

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
            selections, stats_lines, observer_count, residual, marker_issues = (
                split_selector_markers(err)
            )
            selection_obj = selections[0] if len(selections) == 1 else None
            stats_obj = stats_lines[0] if len(stats_lines) == 1 else None
            stats_issues: list[str] = []
            for index, obj in enumerate(stats_lines):
                for issue in validate_stats_object(obj):
                    stats_issues.append(f"stats line {index + 1}: {issue}")

            selection_ok = (
                len(selections) == 1
                and selection_obj is not None
                and selection_obj.get("selected") is spec["expect_selected"]
                and selection_obj.get("reason") == spec["expect_reason"]
            )
            expected_stats_count = 1 if spec["expect_stats"] else 0
            stats_contract_ok = (
                len(stats_lines) == expected_stats_count
                and not stats_issues
                and observer_count == 0
            )
            stats_totals = aggregate_stats(stats_lines)
            if spec["expect_stats"] and stats_totals is not None:
                if stats_totals["native_calls"] <= 0:
                    stats_contract_ok = False
                    stats_issues.append("dispatch stats recorded zero native calls")

            selection_issues = list(marker_issues)
            if not selection_ok:
                selection_issues.append("selector decision does not match arm")
            stats_issues_all = list(stats_issues)
            if len(stats_lines) != expected_stats_count:
                stats_issues_all.append("unexpected stats marker count")
            if observer_count != 0:
                stats_issues_all.append("observer/attribution stats marker present")

            reply_marker_count = stdout_text.count(REPLY)
            stdout_exact = out == EXPECTED_STDOUT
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
                "/login" in stdout_text
                or "/login" in stderr_text
                or "/login" in log_text
                or "copilot login" in log_text.lower()
            )
            log_markers = {
                "offline_mode_logged": "Running in offline mode" in log_text,
                "custom_provider_anthropic_logged": (
                    "Using custom provider: type=anthropic" in log_text
                ),
                "github_login_logged": (
                    "/login" in log_text or "copilot login" in log_text.lower()
                ),
            }

            result = {
                "sequence": sequence,
                "block_index": block_index,
                "position": position,
                "arm": arm_name,
                "arm_label": spec["label"],
                "selector_flags": spec["flags"],
                "exit_status": exit_status,
                "timed_out": timed_out,
                "request_timed_out": request_timed_out,
                "request_count": len(request_records),
                "requests": request_records,
                "single_request": single_request,
                "reply_marker_count": reply_marker_count,
                "stdout_exact": stdout_exact,
                "reply_correct": stdout_exact and reply_marker_count == 1,
                "stdout_bytes": len(out),
                "stderr_bytes": len(err),
                "stdout_sha256": sha256_bytes(out),
                "stderr_sha256": sha256_bytes(err),
                "stderr_residual_bytes": len(residual),
                "stderr_residual_sha256": sha256_bytes(residual),
                "selection": selection_obj,
                "selection_records": len(selections),
                "stats_records": len(stats_lines),
                "stats": stats_lines,
                "stats_totals": stats_totals,
                "observer_stats_records": observer_count,
                "marker_issues": selection_issues + stats_issues_all,
                "memory": summarize_memory(samples),
                "wall_ms": wall_ms,
                "proc_proof": proc_proof,
                "login_prompt_seen": login_prompt_seen,
                "log_markers": log_markers,
                "permission_flags_passed": passed_permission_flags,
                "permission_flags_in_cmdline": (
                    proc_proof["permission_grant_flags_in_cmdline"]
                    if proc_proof
                    else []
                ),
                "child_env": env_report,
                "workspace": {
                    "home_initially_empty": home_initially_empty,
                    "work_initially_empty": work_initially_empty,
                    "home_files_created": state["home_files_created"],
                    "trusted_folder_persisted": state["trusted_folder_persisted"],
                    "workdir_unchanged": state["workdir_unchanged"],
                },
                "disposable_cleaned": False,
                "credentials": {
                    "github_token_env_present": False,
                    "provider_api_key_env_present": False,
                    "provider_bearer_token_env_present": False,
                    "request_auth_headers": request_auth_headers,
                },
                "prompt_bytes": len(PROMPT.encode()),
                "prompt_sha256": sha256_text(PROMPT),
                "reply_bytes": len(REPLY.encode()),
                "reply_sha256": sha256_text(REPLY),
                "expected_stdout_sha256": sha256_bytes(EXPECTED_STDOUT),
            }

    result["disposable_cleaned"] = not root_ref.exists() if root_ref else False
    issues = trial_issues(result, spec)
    result["issues"] = issues
    result["correct"] = not issues
    result["failure"] = (
        None
        if not issues
        else {"class": "trial_validation_failure", "issues": issues}
    )
    return result


def trial_issues(trial: dict, spec: dict) -> list[str]:
    issues: list[str] = []
    if trial.get("timed_out") or trial.get("request_timed_out"):
        issues.append("trial_or_request_timeout")
    if trial.get("exit_status") != 0:
        issues.append("nonzero_exit")
    if trial.get("request_count") != 1:
        issues.append("provider_request_count_not_one")
    if trial.get("single_request") is not True:
        issues.append("provider_request_contract_invalid")
    if trial.get("reply_marker_count") != 1:
        issues.append("reply_marker_count_not_one")
    if trial.get("stdout_exact") is not True:
        issues.append("stdout_not_exact_identical_response")
    if trial.get("stdout_sha256") != sha256_bytes(EXPECTED_STDOUT):
        issues.append("stdout_digest_mismatch")
    if trial.get("login_prompt_seen") is not False:
        issues.append("login_prompt_seen")
    if trial.get("log_markers", {}).get("github_login_logged") is not False:
        issues.append("github_login_logged")
    if trial.get("log_markers", {}).get("offline_mode_logged") is not True:
        issues.append("offline_mode_log_missing")
    if trial.get("log_markers", {}).get("custom_provider_anthropic_logged") is not True:
        issues.append("custom_provider_log_missing")
    if trial.get("permission_flags_passed"):
        issues.append("permission_flags_passed")
    if trial.get("permission_flags_in_cmdline"):
        issues.append("permission_flags_in_cmdline")
    if trial.get("marker_issues"):
        issues.append("selector_or_stats_marker_issue")
    selection = trial.get("selection")
    if (
        trial.get("selection_records") != 1
        or not isinstance(selection, dict)
        or selection.get("selected") is not spec["expect_selected"]
        or selection.get("reason") != spec["expect_reason"]
    ):
        issues.append("selector_decision_mismatch")
    expected_stats = 1 if spec["expect_stats"] else 0
    if trial.get("stats_records") != expected_stats:
        issues.append("stats_record_count_mismatch")
    if trial.get("observer_stats_records") != 0:
        issues.append("observer_or_attribution_stats_present")
    if spec["expect_stats"]:
        stats = trial.get("stats", [])
        has_attribution_key = any(
            isinstance(obj, dict)
            and any(key in obj for key in ATTRIBUTION_STATS_KEYS)
            for obj in stats
        )
        if len(stats) != 1 or has_attribution_key:
            issues.append("stats_attribution_fields_present")
        totals = trial.get("stats_totals") or {}
        if (totals.get("native_calls") or 0) <= 0:
            issues.append("dispatch_native_calls_zero")
    child_env = trial.get("child_env", {})
    if child_env.get("clean") is not True:
        issues.append("child_env_not_clean")
    if child_env.get("node_options_present") is not False:
        issues.append("node_options_env_present")
    if child_env.get("attribution_env_present") is not False:
        issues.append("attribution_env_present")
    if child_env.get("ozma_js_env_keys_present"):
        issues.append("ozma_js_env_present_in_spawn_env")
    creds = trial.get("credentials", {})
    if creds.get("request_auth_headers"):
        issues.append("request_auth_headers_present")
    workspace = trial.get("workspace", {})
    if workspace.get("home_initially_empty") is not True:
        issues.append("home_not_initially_empty")
    if workspace.get("work_initially_empty") is not True:
        issues.append("work_not_initially_empty")
    if workspace.get("trusted_folder_persisted") is not False:
        issues.append("trusted_folder_persisted")
    if workspace.get("workdir_unchanged") is not True:
        issues.append("workdir_changed")
    if trial.get("disposable_cleaned") is not True:
        issues.append("disposable_root_not_cleaned")
    memory = trial.get("memory", {})
    if memory.get("sample_count", 0) < 1:
        issues.append("no_memory_samples")
    if not memory.get("peak_pss_kb") or not memory.get("peak_rss_kb"):
        issues.append("missing_peak_pss_or_rss")
    if not trial.get("wall_ms") or trial["wall_ms"] <= 0:
        issues.append("missing_wall_time")
    proof = trial.get("proc_proof")
    if not isinstance(proof, dict):
        issues.append("missing_process_proof")
    else:
        if proof.get("captured") is not True:
            issues.append("process_proof_not_captured")
        if proof.get("process_count") != 1:
            issues.append("process_count_not_one")
        if proof.get("exe_basenames") != ["ozma-js"]:
            issues.append("unexpected_process_executable")
        if proof.get("all_exe_paths_match_host") is not True:
            issues.append("process_executable_not_host")
        if proof.get("entry_script_basenames") != ["npm-loader.js"]:
            issues.append("entry_script_not_npm_loader")
        if proof.get("libnode_basenames") != ["libnode.so.137"]:
            issues.append("expected_embedded_node24_libnode137_mapping")
        if proof.get("addon_mapping_matches_arm") is not True:
            issues.append("addon_mapping_mismatch")
        if proof.get("preload_argument_matches_arm") is not True:
            issues.append("preload_argument_mismatch")
        if proof.get("optimize_for_size_matches_arm") is not True:
            issues.append("low_memory_argument_mismatch")
        if proof.get("optimize_for_size_arg_present") is not spec["expect_low_memory"]:
            issues.append("unexpected_optimize_for_size_flag")
        if proof.get("permission_grant_flags_in_cmdline"):
            issues.append("permission_flags_in_process_cmdline")
        if proof.get("external_copilot_binary_seen") is not False:
            issues.append("external_copilot_binary_seen")
        if proof.get("native_copilot_mappings") != 0:
            issues.append("native_copilot_mappings_seen")
        if proof.get("proc_env_forbidden_keys_present"):
            issues.append("forbidden_proc_env_keys_present")
        if proof.get("proc_env_credential_keys_present"):
            issues.append("credential_proc_env_keys_present")
        if proof.get("proc_env_node_options_absent") is not True:
            issues.append("proc_env_node_options_present")
        if proof.get("proc_env_attribution_absent") is not True:
            issues.append("proc_env_attribution_present")
    return issues


def summarize_arm(arm_name: str, trials: list[dict]) -> dict:
    spec = ARM_SPECS[arm_name]
    relevant = [trial for trial in trials if trial["arm"] == arm_name]
    correct = [trial for trial in relevant if trial.get("correct") is True]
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
    walls = [
        trial["wall_ms"]
        for trial in relevant
        if trial["wall_ms"] is not None
    ]
    stats_records = [trial["stats_records"] for trial in relevant]
    native_calls = [
        trial["stats_totals"]["native_calls"]
        for trial in relevant
        if trial.get("stats_totals")
    ]
    stdout_hashes = sorted(
        {trial["stdout_sha256"] for trial in relevant if trial["stdout_sha256"]}
    )
    return {
        "label": spec["label"],
        "selector_flags": spec["flags"],
        "expect_selected": spec["expect_selected"],
        "expect_reason": spec["expect_reason"],
        "expect_stats": spec["expect_stats"],
        "expect_addon": spec["expect_addon"],
        "expect_low_memory": spec["expect_low_memory"],
        "status": "ok" if len(correct) == len(relevant) and relevant else "failed",
        "trials": len(relevant),
        "correct_trials": len(correct),
        "exit_statuses": [trial["exit_status"] for trial in relevant],
        "request_counts": [trial["request_count"] for trial in relevant],
        "reply_marker_counts": [
            trial["reply_marker_count"] for trial in relevant
        ],
        "stdout_exact_all": all(trial["stdout_exact"] for trial in relevant),
        "unique_stdout_sha256": stdout_hashes,
        "identical_response": len(stdout_hashes) == 1
        and stdout_hashes[0] == sha256_bytes(EXPECTED_STDOUT),
        "stats_records": stats_records,
        "native_calls": native_calls,
        "selection_records": [trial["selection_records"] for trial in relevant],
        "addon_mapped": [
            (trial["proc_proof"] or {}).get("addon_mapped") for trial in relevant
        ],
        "optimize_for_size_arg_present": [
            (trial["proc_proof"] or {}).get("optimize_for_size_arg_present")
            for trial in relevant
        ],
        "median_wall_ms": round(statistics.median(walls), 2) if walls else None,
        "min_wall_ms": min(walls) if walls else None,
        "max_wall_ms": max(walls) if walls else None,
        "median_peak_pss_kb": (
            round(statistics.median(pss), 2) if pss else None
        ),
        "median_peak_rss_kb": (
            round(statistics.median(rss), 2) if rss else None
        ),
        "min_peak_pss_kb": min(pss) if pss else None,
        "max_peak_pss_kb": max(pss) if pss else None,
        "min_peak_rss_kb": min(rss) if rss else None,
        "max_peak_rss_kb": max(rss) if rss else None,
        "issues": sorted(
            {issue for trial in relevant for issue in trial.get("issues", [])}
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
    return [
        pattern
        for pattern in FORBIDDEN_REPORT_PATTERNS
        if re.search(pattern, text)
    ]


def validate_report(report: dict) -> list[str]:
    errors: list[str] = []
    if report.get("experiment") != EXPERIMENT:
        errors.append("unexpected experiment title")
    shared = report.get("shared_host", {})
    if shared.get("shared_host") is not True:
        errors.append("shared host not disclosed")
    if shared.get("exclusive_cpu_memory_isolation") is not False:
        errors.append("exclusive isolation incorrectly claimed")
    if "shared host" not in shared.get("disclosure", "").lower():
        errors.append("shared host disclosure text missing")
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
    if package.get("optional_native_package_present") is not False:
        errors.append("optional native package present")
    artifacts = report.get("artifacts", {})
    for name in ("host", "selector", "preload", "addon"):
        item = artifacts.get(name, {})
        if item.get("unchanged") is not True:
            errors.append(f"artifact changed: {name}")
        if item.get("sha256") != item.get("sha256_after"):
            errors.append(f"artifact digest mismatch: {name}")
    if not str(artifacts.get("host", {}).get("version", "")).startswith("v24."):
        errors.append("host is not embedded Node 24")
    entry = report.get("entry", {})
    if entry.get("basename") != "npm-loader.js":
        errors.append("entry is not npm-loader.js")
    if entry.get("sha256") != probe.EXPECTED_HASHES["npm-loader.js"]:
        errors.append("npm-loader.js hash mismatch")
    if entry.get("used_no_node_options") is not True:
        errors.append("entry/controls did not record no NODE_OPTIONS")
    assembly = report.get("assembly", {})
    if assembly.get("blocks") != BLOCKS:
        errors.append("expected 4 balanced blocks")
    if assembly.get("orders") != [list(order) for order in LATIN_ORDERS]:
        errors.append("balanced rotating orders mismatch")
    if assembly.get("total_trials") != TOTAL_TRIALS:
        errors.append("expected 16 trials")
    if assembly.get("arms") != ARM_ORDER:
        errors.append("arm list mismatch")
    if assembly.get("stats_flag") is not True:
        errors.append("--stats flag not recorded")
    if assembly.get("attribution_stacks_enabled") is not False:
        errors.append("attribution stacks enabled")
    if assembly.get("node_options_used") is not False:
        errors.append("NODE_OPTIONS recorded as used")
    if assembly.get("permission_grants") != []:
        errors.append("permission grants recorded")
    if assembly.get("app_flags", {}).get("permission_grants") != []:
        errors.append("app permission grants recorded")
    if assembly.get("prompt_sha256") != sha256_text(PROMPT):
        errors.append("prompt hash mismatch")
    if assembly.get("reply_sha256") != sha256_text(REPLY):
        errors.append("reply hash mismatch")
    if assembly.get("expected_stdout_sha256") != sha256_bytes(EXPECTED_STDOUT):
        errors.append("expected stdout hash mismatch")
    if assembly.get("stdin") != "closed/devnull":
        errors.append("stdin not closed")

    trials = report.get("trials", [])
    if len(trials) != TOTAL_TRIALS:
        errors.append(f"expected {TOTAL_TRIALS} trials, got {len(trials)}")
    if [trial.get("sequence") for trial in trials] != list(
        range(1, TOTAL_TRIALS + 1)
    ):
        errors.append("trial sequence is not 1..16")
    arm_counts: dict[str, int] = {}
    stdout_hashes = set()
    for trial in trials:
        seq = trial.get("sequence")
        block_index = trial.get("block_index")
        position = trial.get("position")
        arm = trial.get("arm")
        arm_counts[arm] = arm_counts.get(arm, 0) + 1
        if block_index not in range(BLOCKS) or position not in range(4):
            errors.append(f"trial {seq}: invalid block/position")
        elif block_index == (seq - 1) // 4 and position == (seq - 1) % 4:
            if LATIN_ORDERS[block_index][position] != arm:
                errors.append(f"trial {seq}: arm does not match balanced order")
        else:
            errors.append(f"trial {seq}: block/position out of sequence")
        if arm not in ARM_SPECS:
            errors.append(f"trial {seq}: unknown arm")
            continue
        spec = ARM_SPECS[arm]
        if trial.get("selector_flags") != spec["flags"]:
            errors.append(f"trial {seq}: selector flags mismatch")
        if trial.get("correct") is not True:
            errors.append(f"trial {seq}: trial not correct")
        if trial.get("issues"):
            errors.append(f"trial {seq}: issues recorded")
        if trial.get("failure") is not None:
            errors.append(f"trial {seq}: failure recorded on expected-good trial")
        if trial.get("exit_status") != 0:
            errors.append(f"trial {seq}: nonzero exit")
        if trial.get("request_count") != 1:
            errors.append(f"trial {seq}: provider request count not one")
        if trial.get("single_request") is not True:
            errors.append(f"trial {seq}: provider request contract invalid")
        if trial.get("reply_marker_count") != 1:
            errors.append(f"trial {seq}: reply marker count not one")
        if trial.get("stdout_exact") is not True:
            errors.append(f"trial {seq}: stdout not exact")
        if trial.get("stdout_sha256") != sha256_bytes(EXPECTED_STDOUT):
            errors.append(f"trial {seq}: stdout digest mismatch")
        stdout_hashes.add(trial.get("stdout_sha256"))
        if trial.get("login_prompt_seen") is not False:
            errors.append(f"trial {seq}: login prompt seen")
        if trial.get("permission_flags_passed") or trial.get(
            "permission_flags_in_cmdline"
        ):
            errors.append(f"trial {seq}: permission flags present")
        if trial.get("marker_issues"):
            errors.append(f"trial {seq}: marker issues")
        if trial.get("selection_records") != 1:
            errors.append(f"trial {seq}: selection record count")
        selection = trial.get("selection") or {}
        if (
            selection.get("selected") is not spec["expect_selected"]
            or selection.get("reason") != spec["expect_reason"]
        ):
            errors.append(f"trial {seq}: selector decision mismatch")
        expected_stats = 1 if spec["expect_stats"] else 0
        if trial.get("stats_records") != expected_stats:
            errors.append(f"trial {seq}: stats record count mismatch")
        if trial.get("observer_stats_records") != 0:
            errors.append(f"trial {seq}: observer stats present")
        for stats_obj in trial.get("stats", []):
            if any(
                key in stats_obj for key in ATTRIBUTION_STATS_KEYS
            ):
                errors.append(f"trial {seq}: stats attribution keys present")
        if spec["expect_stats"]:
            totals = trial.get("stats_totals") or {}
            if (totals.get("native_calls") or 0) <= 0:
                errors.append(f"trial {seq}: native calls not positive")
        child_env = trial.get("child_env", {})
        if child_env.get("clean") is not True:
            errors.append(f"trial {seq}: child env not clean")
        if child_env.get("node_options_present") is not False:
            errors.append(f"trial {seq}: NODE_OPTIONS present")
        if child_env.get("attribution_env_present") is not False:
            errors.append(f"trial {seq}: attribution env present")
        creds = trial.get("credentials", {})
        if creds.get("request_auth_headers"):
            errors.append(f"trial {seq}: request auth headers")
        workspace = trial.get("workspace", {})
        if workspace.get("trusted_folder_persisted") is not False:
            errors.append(f"trial {seq}: trusted folder persisted")
        if workspace.get("workdir_unchanged") is not True:
            errors.append(f"trial {seq}: workdir changed")
        if workspace.get("home_initially_empty") is not True or workspace.get(
            "work_initially_empty"
        ) is not True:
            errors.append(f"trial {seq}: disposable dirs not initially empty")
        if trial.get("disposable_cleaned") is not True:
            errors.append(f"trial {seq}: disposable root not cleaned")
        memory = trial.get("memory", {})
        if memory.get("sample_count", 0) < 1:
            errors.append(f"trial {seq}: no memory samples")
        if not memory.get("peak_pss_kb") or not memory.get("peak_rss_kb"):
            errors.append(f"trial {seq}: missing peak PSS/RSS")
        if not trial.get("wall_ms") or trial["wall_ms"] <= 0:
            errors.append(f"trial {seq}: missing wall time")
        proof = trial.get("proc_proof")
        if not isinstance(proof, dict) or proof.get("captured") is not True:
            errors.append(f"trial {seq}: missing process proof")
        else:
            if proof.get("process_count") != 1:
                errors.append(f"trial {seq}: process count not one")
            if proof.get("exe_basenames") != ["ozma-js"]:
                errors.append(f"trial {seq}: unexpected executable")
            if proof.get("all_exe_paths_match_host") is not True:
                errors.append(f"trial {seq}: executable not host")
            if proof.get("entry_script_basenames") != ["npm-loader.js"]:
                errors.append(f"trial {seq}: entry script mismatch")
            if proof.get("libnode_basenames") != ["libnode.so.137"]:
                errors.append(f"trial {seq}: libnode 137 mapping mismatch")
            if proof.get("addon_mapping_matches_arm") is not True:
                errors.append(f"trial {seq}: addon mapping mismatch")
            if proof.get("preload_argument_matches_arm") is not True:
                errors.append(f"trial {seq}: preload argument mismatch")
            if proof.get("optimize_for_size_matches_arm") is not True:
                errors.append(f"trial {seq}: optimize-for-size mismatch")
            if proof.get("permission_grant_flags_in_cmdline"):
                errors.append(f"trial {seq}: permission flags in cmdline")
            if proof.get("external_copilot_binary_seen") is not False:
                errors.append(f"trial {seq}: external Copilot binary seen")
            if proof.get("native_copilot_mappings") != 0:
                errors.append(f"trial {seq}: native Copilot mappings")
            if proof.get("proc_env_forbidden_keys_present"):
                errors.append(f"trial {seq}: forbidden proc env keys")
            if proof.get("proc_env_credential_keys_present"):
                errors.append(f"trial {seq}: credential proc env keys")
            if proof.get("proc_env_node_options_absent") is not True:
                errors.append(f"trial {seq}: NODE_OPTIONS in proc env")
            if proof.get("proc_env_attribution_absent") is not True:
                errors.append(f"trial {seq}: attribution in proc env")
    if arm_counts != {arm: TRIALS_PER_ARM for arm in ARM_ORDER}:
        errors.append("each arm must have exactly four trials")
    if len(stdout_hashes) != 1 or stdout_hashes != {
        sha256_bytes(EXPECTED_STDOUT)
    }:
        errors.append("responses are not identical exact expected output")

    arms = report.get("arms", {})
    for arm_name in ARM_ORDER:
        summary = arms.get(arm_name)
        if not isinstance(summary, dict):
            errors.append(f"missing arm summary: {arm_name}")
            continue
        if summary.get("status") != "ok":
            errors.append(f"arm not ok: {arm_name}")
        if summary.get("trials") != TRIALS_PER_ARM:
            errors.append(f"arm trial count mismatch: {arm_name}")
        if summary.get("correct_trials") != TRIALS_PER_ARM:
            errors.append(f"arm correct trial count mismatch: {arm_name}")
        if summary.get("request_counts") != [1] * TRIALS_PER_ARM:
            errors.append(f"arm request counts mismatch: {arm_name}")
        if summary.get("reply_marker_counts") != [1] * TRIALS_PER_ARM:
            errors.append(f"arm reply marker counts mismatch: {arm_name}")
        if summary.get("identical_response") is not True:
            errors.append(f"arm response not identical: {arm_name}")
        expected_stats = (
            [1] * TRIALS_PER_ARM
            if ARM_SPECS[arm_name]["expect_stats"]
            else [0] * TRIALS_PER_ARM
        )
        if summary.get("stats_records") != expected_stats:
            errors.append(f"arm stats records mismatch: {arm_name}")
        if summary.get("issues"):
            errors.append(f"arm has issues: {arm_name}")
        for key in (
            "median_wall_ms",
            "median_peak_pss_kb",
            "median_peak_rss_kb",
        ):
            if not summary.get(key):
                errors.append(f"arm missing {key}: {arm_name}")

    requirements = report.get("requirements", {})
    for key in (
        "four_balanced_blocks",
        "sixteen_trials",
        "four_trials_per_arm",
        "stats_flag_matches_check_loader",
        "no_attribution_stacks",
        "no_node_options",
        "exactly_one_synthetic_response",
        "identical_response_all_trials",
        "no_login_prompt",
        "no_tool_or_folder_grants",
        "loopback_only_namespace",
        "credentials_absent",
        "package_unchanged",
        "artifacts_unchanged",
        "workspace_and_disposable_clean",
        "shared_host_disclosed",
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
    report: dict, arm_summaries: dict, trials: list[dict]
) -> dict:
    return {
        "four_balanced_blocks": report["assembly"]["orders"]
        == [list(order) for order in LATIN_ORDERS]
        and report["assembly"]["blocks"] == BLOCKS,
        "sixteen_trials": len(trials) == TOTAL_TRIALS,
        "four_trials_per_arm": all(
            arm_summaries[name]["trials"] == TRIALS_PER_ARM
            and arm_summaries[name]["correct_trials"] == TRIALS_PER_ARM
            for name in ARM_ORDER
        ),
        "stats_flag_matches_check_loader": report["assembly"]["stats_flag"]
        is True
        and all(
            trial["stats_records"]
            == (1 if ARM_SPECS[trial["arm"]]["expect_stats"] else 0)
            for trial in trials
        ),
        "no_attribution_stacks": all(
            trial["observer_stats_records"] == 0
            and all(
                not any(
                    key in obj for key in ATTRIBUTION_STATS_KEYS
                )
                for obj in trial["stats"]
            )
            and trial["child_env"]["attribution_env_present"] is False
            and (trial["proc_proof"] or {}).get("proc_env_attribution_absent")
            is True
            for trial in trials
        ),
        "no_node_options": all(
            trial["child_env"]["node_options_present"] is False
            and (trial["proc_proof"] or {}).get("proc_env_node_options_absent")
            is True
            for trial in trials
        ),
        "exactly_one_synthetic_response": all(
            trial["request_count"] == 1
            and trial["single_request"] is True
            and trial["reply_marker_count"] == 1
            for trial in trials
        ),
        "identical_response_all_trials": all(
            trial["stdout_exact"] is True
            and trial["stdout_sha256"] == sha256_bytes(EXPECTED_STDOUT)
            for trial in trials
        ),
        "no_login_prompt": all(
            trial["login_prompt_seen"] is False
            and trial["log_markers"]["github_login_logged"] is False
            for trial in trials
        ),
        "no_tool_or_folder_grants": all(
            not trial["permission_flags_passed"]
            and not trial["permission_flags_in_cmdline"]
            and trial["workspace"]["trusted_folder_persisted"] is False
            for trial in trials
        ),
        "loopback_only_namespace": report["network"]["interfaces"] == ["lo"]
        and report["network"]["default_route_present"] is False
        and report["network"]["loopback_connect"] == "allowed"
        and report["network"]["external_connect"] == "denied",
        "credentials_absent": all(
            trial["child_env"]["credential_env_keys_present"] == []
            and trial["credentials"]["request_auth_headers"] == []
            and (trial["proc_proof"] or {}).get(
                "proc_env_credential_keys_present"
            )
            == []
            for trial in trials
        ),
        "package_unchanged": report["package"]["unchanged"] is True,
        "artifacts_unchanged": all(
            report["artifacts"][name]["unchanged"] is True
            for name in ("host", "selector", "preload", "addon")
        ),
        "workspace_and_disposable_clean": all(
            trial["workspace"]["workdir_unchanged"] is True
            and trial["workspace"]["trusted_folder_persisted"] is False
            and trial["disposable_cleaned"] is True
            for trial in trials
        ),
        "shared_host_disclosed": report["shared_host"]["shared_host"] is True
        and report["shared_host"]["exclusive_cpu_memory_isolation"] is False,
        "sanitized_metadata_only": not sanitization_violations(
            json.dumps(report, sort_keys=True)
        ),
    }


def build_limits() -> list[str]:
    return [
        "Separate experiment under controls/loader24 only; prior control reports, sibling experiments, selector tests and preview pins were not edited or replaced.",
        "The unchanged official @github/copilot@1.0.63 npm-loader.js entry and listed embedded Node 24 host, selector, preload and addon were reused unchanged; hashes were checked before and after.",
        "Each trial used one fixed synthetic noninteractive -p prompt and the same deterministic synthetic Anthropic Messages loopback reply; no real inference, tools, edits, GitHub login, account token or provider credential was used.",
        "The selector received --stats as in check_loader.py, but attribution stacks/observer preload, OZMA_JS_ATTRIBUTION and NODE_OPTIONS were not enabled; only numeric OZMA_JS_STATS markers were parsed.",
        "No permission, tool, URL or folder-trust grants were passed; stdin was closed and fresh disposable HOME/TMPDIR/work directories were used per trial.",
        "Trials ran sequentially on a shared host without CPU or memory pinning or exclusive access; PSS includes shared file-backed pages (including libnode and runtime addon mappings), and concurrent host activity may affect sampled memory and elapsed time.",
        "PSS/RSS are /proc smaps_rollup samples summed over the observed process tree at a 3 ms poll interval, including a brief provider hold to capture process proof; this is not a conversation-history memory claim.",
        "Network denial applies only to the private unshare -Urn user/network namespace used by this experiment; it is not a general production sandboxing claim.",
        "Results are one Linux x86-64 host sample of four balanced blocks (four trials per arm) and do not establish update compatibility, interactive behavior, multi-turn state, tool safety or production performance.",
    ]


def parse_args(argv: list[str]):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output", type=Path, default=HERE / "results" / "loader24.json"
    )
    parser.add_argument("--host", type=Path, default=DEFAULT_HOST)
    parser.add_argument("--selector", type=Path, default=DEFAULT_SELECTOR)
    parser.add_argument("--preload", type=Path, default=DEFAULT_PRELOAD)
    parser.add_argument("--addon", type=Path, default=DEFAULT_ADDON)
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

    for key in ("host", "selector", "preload", "addon"):
        path = getattr(args, key)
        setattr(args, key, path.resolve(strict=True))

    acceptance = json.loads(ACCEPTANCE.read_text())
    package_json = json.loads((PACKAGE_ROOT / "package.json").read_text())
    if package_json.get("version") != probe.EXPECTED_VERSION:
        raise SystemExit("official package version is not pinned")
    if package_json.get("buildMetadata", {}).get("gitCommit") != probe.EXPECTED_COMMIT:
        raise SystemExit("official package commit is not pinned")
    files = {}
    for name, expected in acceptance["required_file_sha256"].items():
        path = PACKAGE_ROOT / name
        digest = probe.sha256_file(path)
        if digest != expected:
            raise SystemExit(f"official package file hash mismatch: {name}")
        files[name] = {"sha256": digest, "bytes": path.stat().st_size}
    if probe.sha256_file(LOADER) != probe.EXPECTED_HASHES["npm-loader.js"]:
        raise SystemExit("npm-loader.js hash mismatch")
    optional_present = any(
        (PACKAGE_ROOT.parent / name).exists()
        for name in (
            "copilot-linux-x64",
            "copilot-linux-arm64",
            "copilot-linuxmusl-x64",
            "copilot-linuxmusl-arm64",
            "copilot-darwin-x64",
            "copilot-darwin-arm64",
            "copilot-win32-x64",
            "copilot-win32-arm64",
        )
    )
    if optional_present:
        raise SystemExit("optional native platform package present")
    tree_before, file_count_before = probe.tree_digest(PACKAGE_ROOT)

    paths = {
        "host": args.host,
        "selector": args.selector,
        "preload": args.preload,
        "addon": args.addon,
        "loader": LOADER,
    }
    artifact_before = {}
    for key in ("host", "selector", "preload", "addon"):
        path = paths[key]
        artifact_before[key] = {
            "sha256": probe.sha256_file(path),
            "bytes": path.stat().st_size,
        }
    host_version = probe.runtime_version(paths["host"])
    if not host_version.startswith("v24."):
        raise SystemExit("host is not embedded Node 24")

    load_start = [round(x, 3) for x in os.getloadavg()]
    trials: list[dict] = []
    sequence = 0
    for block_index, order in enumerate(LATIN_ORDERS):
        for position, arm_name in enumerate(order):
            sequence += 1
            trials.append(run_trial(sequence, block_index, position, arm_name, paths))
    load_end = [round(x, 3) for x in os.getloadavg()]

    tree_after, file_count_after = probe.tree_digest(PACKAGE_ROOT)
    package_unchanged = (
        tree_before == tree_after and file_count_before == file_count_after
    )
    artifacts = {}
    for key in ("host", "selector", "preload", "addon"):
        path = paths[key]
        after = probe.sha256_file(path)
        artifacts[key] = {
            "sha256": artifact_before[key]["sha256"],
            "bytes": artifact_before[key]["bytes"],
            "sha256_after": after,
            "unchanged": artifact_before[key]["sha256"] == after,
        }
    artifacts["host"]["version"] = host_version

    arm_summaries = {name: summarize_arm(name, trials) for name in ARM_ORDER}
    report = {
        "experiment": EXPERIMENT,
        "scope": SCOPE,
        "shared_host": {
            "shared_host": True,
            "exclusive_cpu_memory_isolation": False,
            "network_isolation": "unshare -Urn loopback-only private user/network namespace",
            "trial_execution": "sequential",
            "cpu_memory_pinning": "none",
            "load_average_start": load_start,
            "load_average_end": load_end,
            "disclosure": (
                "Trials ran sequentially on a shared host without CPU or memory "
                "pinning or exclusive access. PSS includes shared file-backed "
                "pages and concurrent host workloads may affect sampled memory "
                "and elapsed times; no performance or exclusivity claim."
            ),
        },
        "network": policy,
        "package": {
            "name": "@github/copilot",
            "version": probe.EXPECTED_VERSION,
            "commit": probe.EXPECTED_COMMIT,
            "files": files,
            "package_tree_sha256_before": tree_before,
            "package_tree_sha256_after": tree_after,
            "file_count": file_count_before,
            "optional_native_package_present": False,
            "unchanged": package_unchanged,
        },
        "entry": {
            "basename": "npm-loader.js",
            "sha256": probe.EXPECTED_HASHES["npm-loader.js"],
            "bytes": LOADER.stat().st_size,
            "official_entry_unchanged": True,
            "used_no_node_options": True,
            "used_no_attribution_stacks": True,
        },
        "artifacts": artifacts,
        "assembly": {
            "mode": "noninteractive single -p prompt",
            "blocks": BLOCKS,
            "arms": ARM_ORDER,
            "orders": [list(order) for order in LATIN_ORDERS],
            "trials_per_arm": TRIALS_PER_ARM,
            "total_trials": TOTAL_TRIALS,
            "stats_flag": True,
            "attribution_stacks_enabled": False,
            "node_options_used": False,
            "observer_or_attribution_markers_expected": False,
            "prompt_bytes": len(PROMPT.encode()),
            "prompt_sha256": sha256_text(PROMPT),
            "reply_bytes": len(REPLY.encode()),
            "reply_sha256": sha256_text(REPLY),
            "expected_stdout_sha256": sha256_bytes(EXPECTED_STDOUT),
            "model": MODEL,
            "provider_type": "anthropic",
            "listen_address": "127.0.0.1 ephemeral",
            "offline_mode": True,
            "stdin": "closed/devnull",
            "selector_stats_flag": "--stats",
            "permission_grants": [],
            "app_flags": {
                "mode": MODE_FLAG,
                "common": COMMON_APP_FLAGS,
                "permission_grants": [],
            },
            "arm_flags": {
                name: ARM_SPECS[name]["flags"] for name in ARM_ORDER
            },
        },
        "arms": arm_summaries,
        "trials": trials,
        "requirements": {},
        "limits": build_limits(),
    }
    report["requirements"] = build_requirements(
        report, arm_summaries, trials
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
