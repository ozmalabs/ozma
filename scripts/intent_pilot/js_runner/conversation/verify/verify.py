#!/usr/bin/env python3
"""Verify linked noninteractive Copilot 1.0.63 conversations across arms.

Each arm runs the unchanged official @github/copilot@1.0.63 index.js or
npm-loader.js entry through the embedded ozma-js host (or through the sibling
ozma-chat-run selector) in a private unshare -Urn user/network namespace.  The
selected entry digest is pinned and verified; npm-loader.js requires an
embedded Node 24 host, a clean allow-listed child environment, absent optional
native platform packages and no native/external executable.  A disposable
empty HOME/work directory is used per arm.  Three separate noninteractive prompt
processes are linked with the documented --session-id/--resume options and
share that HOME.  A deterministic synthetic Anthropic Messages loopback model
records request markers and returns marker replies.  Loader resepawn/resume
paths may emit multiple valid OZMA_JS_STATS lines; all lines are recorded and
aggregated, while index.js retains its original one-line stats contract.  No
credentials, login, tool permissions or ambient user state are used.

Read-only helper reuse: session/newer/probe.py supplies the isolated environment,
network policy, disposable directories, /proc proof and synthetic Anthropic
format handler.  This module does not modify probe.py or any sibling artifact.

Reported evidence is sanitized: hashes, booleans, counts, numeric stats and
synthetic marker labels only; no absolute paths, raw process argv, session ids,
captured provider bodies or terminal bytes are written.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import uuid
from contextlib import contextmanager

# Importing session/newer/probe.py must not create sibling cache files.
sys.dont_write_bytecode = True
from http.server import ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
JS_RUNNER = HERE.parent.parent
PROBE_DIR = JS_RUNNER / "session/newer"
if str(PROBE_DIR) not in sys.path:
    sys.path.insert(0, str(PROBE_DIR))
import probe  # noqa: E402

DEFAULT_HOST = JS_RUNNER / "host/target/release/ozma-js"
DEFAULT_PRELOAD = JS_RUNNER / "dispatch/preload.cjs"
DEFAULT_ADDON = JS_RUNNER / "dispatch/target/release/libozma_dispatch.so"
# Sibling of this verify directory: ../profile/target/release/ozma-chat-run
DEFAULT_SELECTOR = HERE.parent / "profile/target/release/ozma-chat-run"
DEFAULT_ENTRY = Path(
    "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot/index.js"
)
DEFAULT_OUTPUT = HERE / "results/conversation.json"

MODEL = probe.MODEL
SESSION_UUID = "0cb916db-26aa-40f2-86b5-1ba81b225fd2"
PROMPTS = [
    "CONV_TURN_01_PROMPT_Q7M2",
    "CONV_TURN_02_PROMPT_R4T8",
    "CONV_TURN_03_PROMPT_W9K5",
]
REPLIES = [
    "CONV_TURN_01_REPLY_B3N6",
    "CONV_TURN_02_REPLY_H8D1",
    "CONV_TURN_03_REPLY_Y2P4",
]
EXPECTED_STDOUT = [(reply + "\n\n").encode("utf-8") for reply in REPLIES]
TURNS = 3

SELECTION_PREFIX = b"OZMA_JS_SELECTION "
STATS_PREFIX = b"OZMA_JS_STATS "
STATS_KEYS = {"native_calls", "fallback_calls", "peak_scratch_bytes"}
MAX_SCRATCH_BYTES = 8194

CREDENTIAL_ENV_KEYS = (
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "GITHUB_PERSONAL_ACCESS_TOKEN",
    "COPILOT_PROVIDER_API_KEY",
    "COPILOT_PROVIDER_BEARER_TOKEN",
)

ENTRY_SPECS = {
    "index.js": {
        "kind": "index",
        "sha256": probe.EXPECTED_HASHES["index.js"],
        "bytes": 16030,
        "allow_multiple_stats": False,
        "requires_node_major": 22,
    },
    "npm-loader.js": {
        "kind": "loader",
        "sha256": probe.EXPECTED_HASHES["npm-loader.js"],
        "bytes": 1310,
        "allow_multiple_stats": True,
        "requires_node_major": 24,
    },
}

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
    "NODE_EXTRA_CA_CERTS",
    "COPILOT_HOME",
    "COPILOT_CACHE_HOME",
    "COPILOT_SHARE_DIR",
    "COPILOT_VOICE_SERVER_MODE",
    "COPILOT_RUN_APP",
    "COPILOT_LOADER_PID",
    "COPILOT_SHUTDOWN_FLUSH",
    "NPM_CONFIG_PREFIX",
    "NPM_CONFIG_CACHE",
    "npm_config_prefix",
    "npm_config_cache",
}

OPTIONAL_NATIVE_PACKAGE_NAMES = (
    "copilot-linux-x64",
    "copilot-linux-arm64",
    "copilot-linuxmusl-x64",
    "copilot-linuxmusl-arm64",
    "copilot-darwin-x64",
    "copilot-darwin-arm64",
    "copilot-win32-x64",
    "copilot-win32-arm64",
)
PERMISSION_FLAGS = {
    "--allow-all",
    "--allow-all-paths",
    "--allow-all-tools",
    "--allow-all-urls",
    "--allow-tool",
    "--allow-url",
    "--yolo",
}

ARM_ORDER = ("direct", "disabled", "dispatch", "low_memory_only", "combined")
ARM_SPECS = {
    "direct": {
        "selector": False,
        "flags": [],
        "expect_selected": None,
        "expect_reason": None,
        "expect_stats": False,
        "expect_addon": False,
        "expect_low_memory": False,
        "label": "direct embedded host",
    },
    "disabled": {
        "selector": True,
        "flags": ["--disable"],
        "expect_selected": False,
        "expect_reason": "disabled",
        "expect_stats": False,
        "expect_addon": False,
        "expect_low_memory": False,
        "label": "disabled selector fallback",
    },
    "dispatch": {
        "selector": True,
        "flags": [],
        "expect_selected": True,
        "expect_reason": "selected",
        "expect_stats": True,
        "expect_addon": True,
        "expect_low_memory": False,
        "label": "dispatch selector",
    },
    "low_memory_only": {
        "selector": True,
        "flags": ["--disable", "--low-memory"],
        "expect_selected": False,
        "expect_reason": "disabled",
        "expect_stats": False,
        "expect_addon": False,
        "expect_low_memory": True,
        "label": "disabled selector with low-memory V8 policy",
    },
    "combined": {
        "selector": True,
        "flags": ["--low-memory"],
        "expect_selected": True,
        "expect_reason": "selected",
        "expect_stats": True,
        "expect_addon": True,
        "expect_low_memory": True,
        "label": "dispatch selector with low-memory V8 policy",
    },
}
SELECTOR_ARMS = [name for name in ARM_ORDER if ARM_SPECS[name]["selector"]]

LIMITS = [
    "Separate verification only: package files, probe.py and sibling artifacts are not edited or replaced.",
    "No credentials, GitHub login/token, provider API key/bearer token, ambient user environment, tool grants or tool permissions were used.",
    "The synthetic loopback model is deterministic and returns text marker replies only; no real inference, file edits, shell commands or tool executions occurred.",
    "Three prompts per arm use documented noninteractive --session-id/--resume linkage across separate processes sharing one disposable empty HOME; the session store is removed with the disposable root.",
    "Provider requests, process maps and numeric stats are sampled per prompt while the application waits for the synthetic model response.",
    "Stats are execution diagnostics only, not timing, compatibility, memory-reduction or production-readiness claims.",
    "Network denial applies only in this probe's private user/network namespace.",
    "Results are one Linux x86-64 sample against the pinned @github/copilot@1.0.63 package.",
    "npm-loader.js is verified only as the pinned fallback loader with optional native platform packages absent under embedded Node 24; its native executable branch is never permitted or exercised.",
]


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce the user/network namespace")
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


def split_selector_markers(
    stderr: bytes,
) -> tuple[list[dict], list[dict], bytes, list[str]]:
    """Extract only documented selector/stats lines and return residual bytes."""
    selections: list[dict] = []
    stats: list[dict] = []
    residual = bytearray()
    issues: list[str] = []
    for raw_line in stderr.splitlines(keepends=True):
        line = raw_line.rstrip(b"\r\n")
        if line.startswith(SELECTION_PREFIX):
            raw_json = line[len(SELECTION_PREFIX) :]
            try:
                obj = json.loads(raw_json.decode("utf-8"))
            except (UnicodeDecodeError, ValueError):
                issues.append("malformed OZMA_JS_SELECTION marker")
                continue
            if not isinstance(obj, dict):
                issues.append("OZMA_JS_SELECTION marker is not an object")
                continue
            if set(obj) != {"selected", "reason"}:
                issues.append("OZMA_JS_SELECTION marker has unexpected keys")
                continue
            if type(obj.get("selected")) is not bool or not isinstance(
                obj.get("reason"), str
            ):
                issues.append("OZMA_JS_SELECTION marker has invalid field types")
                continue
            selections.append(obj)
        elif line.startswith(STATS_PREFIX):
            raw_json = line[len(STATS_PREFIX) :]
            try:
                obj = json.loads(raw_json.decode("utf-8"))
            except (UnicodeDecodeError, ValueError):
                issues.append("malformed OZMA_JS_STATS marker")
                continue
            if not isinstance(obj, dict):
                issues.append("OZMA_JS_STATS marker is not an object")
                continue
            stats.append(obj)
        else:
            residual.extend(raw_line)
    return selections, stats, bytes(residual), issues


def validate_stats_object(obj: object) -> list[str]:
    issues: list[str] = []
    if not isinstance(obj, dict):
        return ["stats marker is not an object"]
    if set(obj) != STATS_KEYS:
        issues.append("stats marker has unexpected keys")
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


def validate_stats_lines(
    stats_lines: list[dict],
    entry_kind: str,
    expect_stats: bool,
) -> list[str]:
    """Validate optional multi-line stats during loader/index respawns.

    index.js keeps its original single-stats-line-per-invocation contract.
    npm-loader.js may emit one or several lines when a respawned child also
    loads the preload; every line must still be a valid numeric records object.
    """
    issues: list[str] = []
    if not expect_stats:
        if stats_lines:
            issues.append("unexpected stats marker on non-dispatch arm")
        return issues
    spec = ENTRY_SPECS.get(entry_kind, ENTRY_SPECS["index.js"])
    if not stats_lines:
        issues.append("selected arm missing stats marker")
        return issues
    if not spec["allow_multiple_stats"] and len(stats_lines) != 1:
        issues.append("index.js selected arm must emit exactly one stats line")
    for index, obj in enumerate(stats_lines):
        object_issues = validate_stats_object(obj)
        if object_issues:
            issues.append(f"stats line {index + 1}: " + "; ".join(object_issues))
    return issues


def entry_spec_for(entry: Path, package_root: Path) -> dict:
    for name, spec in ENTRY_SPECS.items():
        if entry.resolve() == (package_root / name).resolve():
            digest = probe.sha256_file(entry)
            if digest != spec["sha256"]:
                raise SystemExit(f"official entry hash mismatch: {name}")
            if entry.stat().st_size != spec["bytes"]:
                raise SystemExit(f"official entry size mismatch: {name}")
            return {
                "file": name,
                "kind": spec["kind"],
                "sha256": digest,
                "expected_sha256": spec["sha256"],
                "bytes": entry.stat().st_size,
                "pinned_digest_match": True,
                "requires_node_major": spec["requires_node_major"],
                "allow_multiple_stats": spec["allow_multiple_stats"],
            }
    raise SystemExit("entry is not a pinned index.js or npm-loader.js")


def optional_native_package_paths(package_root: Path) -> list[str]:
    """Return any present optional platform packages that could run a binary.

    npm-loader.js resolves @github/copilot-<platform>-<arch> and spawns its
    native executable when present.  The loader verification must fail closed
    unless every candidate is absent.
    """
    roots = [
        package_root.parent,
        package_root.parent.parent / "@github",
        package_root / "node_modules" / "@github",
    ]
    found: set[str] = set()
    for root in roots:
        for name in OPTIONAL_NATIVE_PACKAGE_NAMES:
            if (root / name).exists():
                found.add(name)
        if root.is_dir():
            try:
                for child in root.iterdir():
                    if child.name.startswith("copilot-"):
                        found.add(child.name)
            except OSError:
                pass
    return sorted(found)


def child_env_report(env: dict[str, str]) -> dict:
    keys = sorted(env)
    forbidden_present = sorted(
        key
        for key in keys
        if key in FORBIDDEN_CHILD_ENV_KEYS
        or key.startswith("OZMA_JS_")
        or key.lower().startswith("npm_config_")
    )
    credential_present = sorted(key for key in CREDENTIAL_ENV_KEYS if key in env)
    expected_keys_only = set(keys) == EXPECTED_CHILD_ENV_KEYS
    path_fixed = env.get("PATH") == "/usr/bin:/bin"
    proxies_closed = (
        env.get("HTTP_PROXY") == "http://127.0.0.1:1"
        and env.get("HTTPS_PROXY") == "http://127.0.0.1:1"
        and env.get("ALL_PROXY") == "http://127.0.0.1:1"
        and env.get("NO_PROXY") == "127.0.0.1,localhost"
    )
    clean = bool(
        expected_keys_only
        and path_fixed
        and proxies_closed
        and not forbidden_present
        and not credential_present
    )
    return {
        "keys": keys,
        "expected_keys_only": expected_keys_only,
        "fixed_path_only": path_fixed,
        "proxies_loopback_closed": proxies_closed,
        "forbidden_keys_present": forbidden_present,
        "credential_env_keys_present": credential_present,
        "ambient_env_forwarded": False,
        "clean": clean,
    }


def is_permission_flag(arg: str) -> bool:
    if arg in PERMISSION_FLAGS:
        return True
    return any(arg.startswith(flag + "=") for flag in PERMISSION_FLAGS)


def app_args(turn: int) -> list[str]:
    if turn < 1 or turn > TURNS:
        raise ValueError("turn out of range")
    args = [
        "-p",
        PROMPTS[turn - 1],
        "--disable-builtin-mcps",
        "--no-auto-update",
        "--model",
        MODEL,
        "--silent",
    ]
    if turn == 1:
        args.append(f"--session-id={SESSION_UUID}")
    elif turn == 2:
        args.append(f"--resume={SESSION_UUID}")
    else:
        args.append(f"--session-id={SESSION_UUID}")
    return args


def build_arm_command(
    spec: dict, paths: dict[str, Path], args: list[str]
) -> list[str]:
    entry = str(paths["entry"])
    if not spec["selector"]:
        return [str(paths["host"]), entry, *args]
    command = [
        str(paths["selector"]),
        "--host",
        str(paths["host"]),
        "--preload",
        str(paths["preload"]),
        "--addon",
        str(paths["addon"]),
        "--stats",
        *spec["flags"],
        entry,
        *args,
    ]
    return command


class RecordingModel(probe.Model):
    """Reuse probe.Model's Anthropic SSE handler while keeping exact bodies."""

    def _record(self, method: str, body: bytes, payload: dict) -> None:
        with self.server.record_lock:
            self.server.bodies.append(body)
            self.server.payloads.append(payload)
        super()._record(method, body, payload)


@contextmanager
def recording_model_server():
    server = ThreadingHTTPServer(("127.0.0.1", 0), RecordingModel)
    server.reply = ""
    server.requests = []
    server.bodies = []
    server.payloads = []
    server.record_lock = threading.Lock()
    server.release_event = None
    server.on_request = None
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield server
    finally:
        if server.release_event is not None:
            server.release_event.set()
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def _collect_block_types(node, types: list[str]) -> None:
    if isinstance(node, list):
        for item in node:
            _collect_block_types(item, types)
    elif isinstance(node, dict):
        value = node.get("type")
        if isinstance(value, str):
            types.append(value)
        for child in node.values():
            if isinstance(child, (dict, list)):
                _collect_block_types(child, types)


def analyze_request(
    payload: dict, record: dict, turn: int, requests_this_turn: int
) -> tuple[dict, list[str]]:
    issues: list[str] = []
    messages = payload.get("messages")
    if not isinstance(messages, list):
        messages = []
        issues.append("provider payload messages is not a list")
    roles = [m.get("role") for m in messages if isinstance(m, dict)]
    expected_roles = ["user", "assistant"] * (turn - 1) + ["user"]
    serialized = json.dumps(messages, ensure_ascii=False, sort_keys=True)
    prompt_hits = [i for i in range(1, TURNS + 1) if PROMPTS[i - 1] in serialized]
    reply_hits = [i for i in range(1, TURNS + 1) if REPLIES[i - 1] in serialized]
    block_types: list[str] = []
    _collect_block_types(messages, block_types)
    tool_use_blocks = block_types.count("tool_use")
    tool_result_blocks = block_types.count("tool_result")

    expected_prompts = list(range(1, turn + 1))
    expected_replies = list(range(1, turn))
    if requests_this_turn != 1:
        issues.append("unexpected provider request count for turn")
    if record.get("method") != "POST" or record.get("path") != "/v1/messages":
        issues.append("provider request is not POST /v1/messages")
    if record.get("model") != MODEL or payload.get("model") != MODEL:
        issues.append("provider request model mismatch")
    if record.get("stream") is not True or payload.get("stream") is not True:
        issues.append("provider request is not streaming")
    if record.get("auth_headers"):
        issues.append("provider request carried auth headers")
    if len(messages) != 2 * turn - 1:
        issues.append("conversation message count is not 2*turn-1")
    if roles != expected_roles:
        issues.append("conversation roles do not alternate user/assistant")
    if prompt_hits != expected_prompts:
        issues.append("request prompt markers do not match linked history")
    if reply_hits != expected_replies:
        issues.append("request reply markers do not match linked history")
    if tool_use_blocks or tool_result_blocks:
        issues.append("tool blocks seen in provider messages")

    report = {
        "request_count_this_turn": requests_this_turn,
        "method": record.get("method"),
        "path": record.get("path"),
        "model": record.get("model"),
        "stream": record.get("stream"),
        "messages": len(messages),
        "payload_bytes": record.get("bytes"),
        "auth_headers": record.get("auth_headers", []),
        "roles": roles,
        "prompt_markers_present": prompt_hits,
        "reply_markers_present": reply_hits,
        "current_prompt_marker_present": turn in prompt_hits,
        "future_prompt_markers_absent": not any(
            i in prompt_hits for i in range(turn + 1, TURNS + 1)
        ),
        "linked_history_complete": prompt_hits == expected_prompts
        and reply_hits == expected_replies,
        "tool_use_blocks": tool_use_blocks,
        "tool_result_blocks": tool_result_blocks,
        "block_types": sorted(set(block_types)),
        "tool_execution_in_request": bool(tool_use_blocks or tool_result_blocks),
        "valid": not issues,
    }
    return report, issues


def capture_process_maps(
    root_pid: int,
    host: Path,
    addon: Path,
    preload: Path,
    entry: Path,
) -> tuple[dict, dict]:
    proof = probe.capture_proc_proof(root_pid, host)
    pids = probe.process_tree(root_pid)
    addon_real = os.path.realpath(addon)
    entry_real = os.path.realpath(entry)
    preload_real = os.path.realpath(preload)
    addon_mapped = False
    addon_basenames: set[str] = set()
    entry_arg_present = False
    preload_arg_present = False
    optimize_arg_present = False
    permission_flags: set[str] = set()
    native_executable_cmdline_args = 0
    for pid in pids:
        try:
            maps_lines = Path(f"/proc/{pid}/maps").read_text().splitlines()
        except OSError:
            maps_lines = []
        for line in maps_lines:
            parts = line.split(maxsplit=5)
            if len(parts) != 6 or not parts[5].startswith("/"):
                continue
            mapped = parts[5]
            try:
                mapped_real = os.path.realpath(mapped)
            except OSError:
                mapped_real = mapped
            if mapped_real == addon_real or Path(mapped).name == addon.name:
                addon_mapped = True
                addon_basenames.add(Path(mapped).name)
        try:
            raw = Path(f"/proc/{pid}/cmdline").read_bytes()
        except OSError:
            raw = b""
        cmdline = [
            part.decode("utf-8", "replace") for part in raw.split(b"\0") if part
        ]
        if entry_real in {os.path.realpath(arg) for arg in cmdline if arg.startswith("/")}:
            entry_arg_present = True
        for index, arg in enumerate(cmdline):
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
                native_executable_cmdline_args += 1
    maps_report = {
        "process_count": proof.get("process_count", len(pids)),
        "addon_mapped": addon_mapped,
        "addon_mapping_basenames": sorted(addon_basenames),
        "entry_arg_present": entry_arg_present,
        "preload_required_arg_present": preload_arg_present,
        "optimize_for_size_arg_present": optimize_arg_present,
        "permission_grant_flags_in_cmdline": sorted(permission_flags),
        "permission_grant_flags_present": bool(permission_flags),
        "native_executable_cmdline_args": native_executable_cmdline_args,
        "native_executable_cmdline_seen": native_executable_cmdline_args > 0,
    }
    return proof, maps_report


def package_snapshot(package_root: Path, entry: Path, entry_info: dict) -> dict:
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != probe.EXPECTED_VERSION:
        raise SystemExit("unexpected package version")
    if package_json.get("buildMetadata", {}).get("gitCommit") != probe.EXPECTED_COMMIT:
        raise SystemExit("unexpected package commit")
    files = {}
    for name in ("index.js", "app.js", "npm-loader.js"):
        path = package_root / name
        digest = probe.sha256_file(path)
        if digest != probe.EXPECTED_HASHES[name]:
            raise SystemExit(f"official file hash mismatch: {name}")
        files[name] = {"sha256": digest, "bytes": path.stat().st_size}
    expected_entry = package_root / entry_info["file"]
    if entry.resolve() != expected_entry.resolve():
        raise SystemExit("entry does not resolve to the verified package entry")
    if files[entry_info["file"]]["sha256"] != entry_info["expected_sha256"]:
        raise SystemExit("verified entry digest mismatch")
    optional_present = optional_native_package_paths(package_root)
    if optional_present:
        raise SystemExit("optional native platform package present")
    tree_digest, file_count = probe.tree_digest(package_root)
    return {
        "name": "@github/copilot",
        "version": probe.EXPECTED_VERSION,
        "commit": probe.EXPECTED_COMMIT,
        "files": files,
        "optional_native_package_present": bool(optional_present),
        "optional_native_packages": optional_present,
        "package_tree_sha256": tree_digest,
        "file_count": file_count,
    }


def artifact_snapshot(paths: dict[str, Path]) -> dict:
    return {
        name: {
            "sha256": probe.sha256_file(path),
            "bytes": path.stat().st_size,
        }
        for name, path in paths.items()
    }


def run_arm(
    arm_name: str,
    paths: dict[str, Path],
    timeout: float,
    entry_info: dict,
) -> tuple[dict, dict]:
    spec = ARM_SPECS[arm_name]
    root_ref = None
    raw = {"stdouts": [], "stderrs": [], "residual_stderrs": []}
    turns: list[dict] = []
    arm_issues: list[str] = []
    login_prompt_seen = False
    work_unchanged_after_each_turn: list[bool] = []
    permission_flags_passed: set[str] = set()
    with probe.disposable() as (root, home, work):
        root_ref = root
        home_initially_empty = not any(home.iterdir())
        work_initially_empty = not any(work.iterdir())
        with recording_model_server() as server:
            provider = {
                "COPILOT_PROVIDER_BASE_URL": (
                    f"http://127.0.0.1:{server.server_port}"
                ),
                "COPILOT_PROVIDER_TYPE": "anthropic",
                "COPILOT_MODEL": MODEL,
            }
            env = probe.child_env(root, home, provider)
            env_report = child_env_report(env)
            credential_keys_present = env_report["credential_env_keys_present"]
            if not env_report["clean"]:
                arm_issues.append("child environment is not clean")
            for turn in range(1, TURNS + 1):
                session_args = app_args(turn)
                permission_flags_passed.update(
                    arg for arg in session_args if is_permission_flag(arg)
                )
                command = build_arm_command(spec, paths, session_args)
                server.reply = REPLIES[turn - 1]
                release = threading.Event()
                request_seen = threading.Event()
                server.release_event = release
                server.on_request = lambda _record, ev=request_seen: ev.set()
                start_requests = len(server.requests)
                start_bodies = len(server.bodies)
                proc = subprocess.Popen(
                    command,
                    cwd=str(work),
                    env=env,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                )
                try:
                    if not request_seen.wait(timeout=timeout):
                        release.set()
                        try:
                            proc.communicate(timeout=10)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.communicate()
                        raise RuntimeError(
                            f"synthetic provider did not receive arm {arm_name} turn {turn}"
                        )
                    proof, maps_report = capture_process_maps(
                        proc.pid,
                        paths["host"],
                        paths["addon"],
                        paths["preload"],
                        paths["entry"],
                    )
                    release.set()
                    try:
                        out, err = proc.communicate(timeout=timeout)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        out, err = proc.communicate()
                        raise RuntimeError(
                            f"arm {arm_name} turn {turn} did not exit cleanly"
                        )
                finally:
                    server.on_request = None
                    release.set()
                    if proc.poll() is None:
                        proc.terminate()
                        try:
                            proc.wait(timeout=3)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.wait(timeout=3)
                new_requests = server.requests[start_requests:]
                new_bodies = server.bodies[start_bodies:]
                new_payloads = server.payloads[start_bodies:]
                if new_requests and new_payloads:
                    request_report, request_issues = analyze_request(
                        new_payloads[0],
                        new_requests[0],
                        turn,
                        len(new_requests),
                    )
                else:
                    request_report, request_issues = analyze_request(
                        {}, {}, turn, len(new_requests)
                    )
                arm_issues.extend(f"turn {turn}: {item}" for item in request_issues)

                selection_lines, stats_lines, residual, marker_issues = (
                    split_selector_markers(err)
                )
                marker_contract_issues = list(marker_issues)
                expected_selection_count = 1 if spec["selector"] else 0
                if len(selection_lines) != expected_selection_count:
                    marker_contract_issues.append(
                        "unexpected OZMA_JS_SELECTION line count"
                    )
                selection_obj = (
                    selection_lines[0] if len(selection_lines) == 1 else None
                )
                stats_obj = (
                    stats_lines[0]
                    if len(stats_lines) == 1
                    else aggregate_stats(stats_lines)
                )
                stats_aggregate = aggregate_stats(stats_lines)
                if spec["selector"] and selection_obj is not None:
                    if (
                        selection_obj.get("selected") is not spec["expect_selected"]
                        or selection_obj.get("reason") != spec["expect_reason"]
                    ):
                        marker_contract_issues.append(
                            "selector decision does not match expected arm"
                        )
                stats_issues = validate_stats_lines(
                    stats_lines, entry_info["file"], spec["expect_stats"]
                )
                marker_contract_issues.extend(stats_issues)
                arm_issues.extend(
                    f"turn {turn}: {item}" for item in marker_contract_issues
                )

                stdout_exact = out == EXPECTED_STDOUT[turn - 1]
                stderr_residual_empty = residual == b""
                if not stdout_exact:
                    arm_issues.append(f"turn {turn}: stdout is not exact expected reply")
                if not stderr_residual_empty:
                    arm_issues.append(f"turn {turn}: unexpected stderr content")
                login_prompt_seen = login_prompt_seen or (
                    b"/login" in out or b"/login" in err
                )
                work_unchanged = not any(work.iterdir())
                work_unchanged_after_each_turn.append(work_unchanged)
                if not work_unchanged:
                    arm_issues.append(f"turn {turn}: work directory changed")
                raw["stdouts"].append(out)
                raw["stderrs"].append(err)
                raw["residual_stderrs"].append(residual)
                turns.append(
                    {
                        "turn": turn,
                        "session_link": (
                            "new --session-id"
                            if turn == 1
                            else ("--resume" if turn == 2 else "existing --session-id")
                        ),
                        "exit_status": proc.returncode,
                        "signal": -proc.returncode if proc.returncode < 0 else None,
                        "clean_exit": proc.returncode == 0,
                        "stdout_bytes": len(out),
                        "stdout_sha256": probe.sha256_bytes(out),
                        "stdout_matches_expected": stdout_exact,
                        "stderr_bytes": len(err),
                        "stderr_sha256": probe.sha256_bytes(err),
                        "stderr_residual_bytes": len(residual),
                        "stderr_residual_sha256": probe.sha256_bytes(residual),
                        "stderr_residual_empty": stderr_residual_empty,
                        "login_prompt_seen": b"/login" in out or b"/login" in err,
                        "permission_flags_passed": sorted(
                            arg for arg in session_args if is_permission_flag(arg)
                        ),
                        "selection": selection_obj,
                        "stats": stats_obj,
                        "stats_lines": stats_lines,
                        "stats_line_count": len(stats_lines),
                        "stats_aggregate": stats_aggregate,
                        "markers_valid": not marker_contract_issues,
                        "stats_numeric_valid": not stats_issues,
                        "request_count_this_turn": len(new_requests),
                        "request": request_report,
                        "proc_proof": proof,
                        "process_maps": maps_report,
                        "workdir_unchanged": work_unchanged,
                    }
                )
            state = probe.home_state(home, work)
            log_files = sorted(home.rglob("*.log"))
            log_text = ""
            for log_path in log_files:
                try:
                    log_text += log_path.read_text(encoding="utf-8", errors="replace")
                except OSError:
                    pass
            log_markers = {
                "offline_mode_logged": "Running in offline mode" in log_text,
                "custom_provider_anthropic_logged": (
                    "Using custom provider: type=anthropic" in log_text
                ),
                "github_login_logged": "/login" in log_text
                or "copilot login" in log_text.lower(),
            }
            if not log_markers["offline_mode_logged"]:
                arm_issues.append("offline mode log marker missing")
            if not log_markers["custom_provider_anthropic_logged"]:
                arm_issues.append("custom anthropic provider log marker missing")
            if log_markers["github_login_logged"]:
                arm_issues.append("GitHub login marker seen in logs")
            if state["trusted_folder_persisted"]:
                arm_issues.append("trusted folder persisted in disposable home")
    disposable_cleaned = not root_ref.exists() if root_ref else False
    if not disposable_cleaned:
        arm_issues.append("disposable root was not cleaned")
    if not home_initially_empty:
        arm_issues.append("disposable HOME was not initially empty")
    if not work_initially_empty:
        arm_issues.append("disposable work directory was not initially empty")
    if login_prompt_seen:
        arm_issues.append("login prompt seen")
    if credential_keys_present:
        arm_issues.append("credential environment variable present")

    all_stats_objects = [
        item for turn in turns for item in turn.get("stats_lines", [])
    ]
    native_calls_total = sum(int(s["native_calls"]) for s in all_stats_objects)
    fallback_calls_total = sum(int(s["fallback_calls"]) for s in all_stats_objects)
    peak_scratch_max = max(
        (int(s["peak_scratch_bytes"]) for s in all_stats_objects), default=0
    )
    stats_line_counts = [int(turn.get("stats_line_count", 0)) for turn in turns]
    if spec["expect_stats"]:
        if native_calls_total <= 0:
            arm_issues.append("dispatch arm recorded zero native calls")
    elif all_stats_objects:
        arm_issues.append("non-dispatch arm unexpectedly recorded stats")

    arm_report = {
        "label": spec["label"],
        "selector_used": spec["selector"],
        "selector_flags": list(spec["flags"]),
        "selected_expected": spec["expect_selected"],
        "reason_expected": spec["expect_reason"],
        "dispatch_expected": spec["expect_stats"],
        "addon_mapped_expected": spec["expect_addon"],
        "low_memory_expected": spec["expect_low_memory"],
        "optimize_for_size_expected": spec["expect_low_memory"],
        "preload_required_expected": spec["expect_selected"] is True,
        "turns": turns,
        "provider_requests_total": sum(
            turn["request_count_this_turn"] for turn in turns
        ),
        "all_clean_exit": all(turn["clean_exit"] for turn in turns),
        "all_stdout_exact": all(turn["stdout_matches_expected"] for turn in turns),
        "all_stderr_residual_empty": all(
            turn["stderr_residual_empty"] for turn in turns
        ),
        "all_request_markers_valid": all(
            turn["request"]["valid"] for turn in turns
        ),
        "all_tool_blocks_absent": all(
            turn["request"]["tool_use_blocks"] == 0
            and turn["request"]["tool_result_blocks"] == 0
            for turn in turns
        ),
        "all_linked_history_complete": all(
            turn["request"]["linked_history_complete"] for turn in turns
        ),
        "all_process_maps_valid": all(
            _turn_maps_valid(arm_name, turn) for turn in turns
        ),
        "all_markers_valid": all(turn["markers_valid"] for turn in turns),
        "all_stats_numeric_valid": all(
            turn["stats_numeric_valid"] for turn in turns
        ),
        "stats_totals": (
            {
                "native_calls": native_calls_total,
                "fallback_calls": fallback_calls_total,
                "peak_scratch_bytes_max": peak_scratch_max,
            }
            if spec["expect_stats"]
            else None
        ),
        "stats_line_counts": stats_line_counts,
        "stats_records_total": sum(stats_line_counts),
        "multiple_stats_lines_observed": any(count > 1 for count in stats_line_counts),
        "state": {
            "home_initially_empty": home_initially_empty,
            "work_initially_empty": work_initially_empty,
            "home_files_created": state["home_files_created"],
            "log_files_created": len(log_files),
            "trusted_folder_persisted": state["trusted_folder_persisted"],
            "workdir_unchanged": state["workdir_unchanged"]
            and all(work_unchanged_after_each_turn),
            "disposable_cleaned": disposable_cleaned,
            "login_prompt_seen": login_prompt_seen,
            "credential_env_keys_present": credential_keys_present,
            "credentials_in_child_env": bool(credential_keys_present),
            "permission_flags_passed": sorted(permission_flags_passed),
            "permission_grants_passed": bool(permission_flags_passed),
            "environment": env_report,
            "clean_env": env_report["clean"],
            "log_markers": log_markers,
        },
        "issues": arm_issues,
    }
    return arm_report, raw


def _turn_maps_valid(arm_name: str, turn: dict) -> bool:
    spec = ARM_SPECS[arm_name]
    proof = turn["proc_proof"]
    maps = turn["process_maps"]
    return bool(
        proof.get("process_count", 0) >= 1
        and proof.get("all_executables_same_as_ozma_js") is True
        and proof.get("all_exe_hashes_match_ozma_js") is True
        and proof.get("libnode_mapped") is True
        and proof.get("external_copilot_binary_seen") is False
        and proof.get("native_copilot_mappings") == 0
        and maps.get("addon_mapped") is spec["expect_addon"]
        and maps.get("preload_required_arg_present") is (spec["expect_selected"] is True)
        and maps.get("optimize_for_size_arg_present") is spec["expect_low_memory"]
        and maps.get("entry_arg_present") is True
        and maps.get("permission_grant_flags_present") is False
        and maps.get("native_executable_cmdline_seen") is not True
    )


def resolve_arm_names(raw: str | None, direct_only: bool) -> list[str]:
    if direct_only:
        return ["direct"]
    text = "all" if raw is None or not raw.strip() else raw.strip()
    if text.lower() == "all":
        return list(ARM_ORDER)
    requested: set[str] = set()
    for token in text.split(","):
        name = token.strip().lower().replace("-", "_")
        if not name:
            continue
        if name not in ARM_SPECS:
            raise SystemExit(f"unknown arm: {token.strip()}")
        requested.add(name)
    if not requested:
        raise SystemExit("no arms requested")
    return [name for name in ARM_ORDER if name in requested]


def build_report(
    package_before: dict,
    package_after: dict,
    artifacts_before: dict,
    artifacts_after: dict,
    network: dict,
    requested_arms: list[str],
    executed_arms: list[str],
    skipped_arms: dict[str, str],
    arms: dict[str, dict],
    raw: dict[str, dict],
    issues: list[str],
    entry_info: dict,
    host_runtime: dict,
    native_guard: dict,
) -> dict:
    package = dict(package_before)
    package["package_tree_sha256_before"] = package_before["package_tree_sha256"]
    package["package_tree_sha256_after"] = package_after["package_tree_sha256"]
    package["file_count_before"] = package_before["file_count"]
    package["file_count_after"] = package_after["file_count"]
    package.pop("package_tree_sha256", None)
    package.pop("file_count", None)
    package["unchanged"] = bool(
        package_before["package_tree_sha256"] == package_after["package_tree_sha256"]
        and package_before["file_count"] == package_after["file_count"]
        and all(
            package_before["files"][name] == package_after["files"][name]
            and package_after["files"][name]["sha256"]
            == probe.EXPECTED_HASHES[name]
            for name in ("index.js", "app.js", "npm-loader.js")
        )
    )

    artifacts = {}
    for name in sorted(artifacts_before):
        before = artifacts_before[name]
        after = artifacts_after.get(name, {})
        artifacts[name] = {
            "sha256": before["sha256"],
            "bytes": before["bytes"],
            "unchanged": before == after,
        }

    all_stdout_same = True
    all_residual_same = True
    all_exit_same = True
    request_signatures: list[tuple] = []
    for turn_index in range(TURNS):
        outs = [raw[name]["stdouts"][turn_index] for name in executed_arms]
        residuals = [
            raw[name]["residual_stderrs"][turn_index] for name in executed_arms
        ]
        exits = [arms[name]["turns"][turn_index]["exit_status"] for name in executed_arms]
        all_stdout_same = all_stdout_same and all(out == outs[0] for out in outs)
        all_residual_same = all_residual_same and all(
            residual == residuals[0] for residual in residuals
        )
        all_exit_same = all_exit_same and all(code == exits[0] for code in exits)
        for name in executed_arms:
            req = arms[name]["turns"][turn_index]["request"]
            request_signatures.append(
                (
                    turn_index + 1,
                    req.get("method"),
                    req.get("path"),
                    req.get("model"),
                    req.get("stream"),
                    req.get("messages"),
                    tuple(req.get("roles", [])),
                    tuple(req.get("prompt_markers_present", [])),
                    tuple(req.get("reply_markers_present", [])),
                    tuple(req.get("auth_headers", [])),
                    req.get("tool_use_blocks"),
                    req.get("tool_result_blocks"),
                )
            )
    request_signatures_same = True
    for turn_index in range(TURNS):
        turn_signatures = [
            sig for sig in request_signatures if sig[0] == turn_index + 1
        ]
        if not turn_signatures or any(
            sig != turn_signatures[0] for sig in turn_signatures
        ):
            request_signatures_same = False

    per_turn_expected_match = all(
        arms[name]["all_stdout_exact"] for name in executed_arms
    )
    all_turns_clean = all(arms[name]["all_clean_exit"] for name in executed_arms)
    all_markers = all(arms[name]["all_markers_valid"] for name in executed_arms)
    all_stats_valid = all(
        arms[name]["all_stats_numeric_valid"] for name in executed_arms
    )
    all_maps_valid = all(
        arms[name]["all_process_maps_valid"] for name in executed_arms
    )
    all_requests_valid = all(
        arms[name]["all_request_markers_valid"]
        and arms[name]["all_linked_history_complete"]
        for name in executed_arms
    )
    no_tool_blocks = all(
        arms[name]["all_tool_blocks_absent"] for name in executed_arms
    )
    no_permission_grants = all(
        not arms[name]["state"]["permission_grants_passed"] for name in executed_arms
    )
    no_login = all(
        not arms[name]["state"]["login_prompt_seen"] for name in executed_arms
    ) and all(
        not arms[name]["state"]["log_markers"]["github_login_logged"]
        for name in executed_arms
    )
    no_credentials = all(
        not arms[name]["state"]["credentials_in_child_env"]
        for name in executed_arms
    )
    homes_clean = all(
        arms[name]["state"]["home_initially_empty"]
        and arms[name]["state"]["work_initially_empty"]
        and arms[name]["state"]["disposable_cleaned"]
        and arms[name]["state"]["trusted_folder_persisted"] is False
        and arms[name]["state"]["workdir_unchanged"]
        for name in executed_arms
    )
    logs_valid = all(
        arms[name]["state"]["log_markers"]["offline_mode_logged"]
        and arms[name]["state"]["log_markers"]["custom_provider_anthropic_logged"]
        for name in executed_arms
    )
    all_source_unchanged = package["unchanged"] is True
    all_artifacts_unchanged = all(
        item["unchanged"] is True for item in artifacts.values()
    )
    provider_requests_per_arm = {
        name: arms[name]["provider_requests_total"] for name in executed_arms
    }
    all_three_requests = all(
        count == TURNS for count in provider_requests_per_arm.values()
    )
    all_exit_zero = all(
        arms[name]["all_clean_exit"] for name in executed_arms
    )
    no_external_copilot = all(
        turn["proc_proof"].get("native_copilot_mappings") == 0
        and turn["proc_proof"].get("external_copilot_binary_seen") is False
        and turn["proc_proof"].get("all_executables_same_as_ozma_js") is True
        and turn["proc_proof"].get("all_exe_hashes_match_ozma_js") is True
        and turn["proc_proof"].get("libnode_mapped") is True
        and turn.get("process_maps", {}).get("native_executable_cmdline_seen")
        is not True
        for name in executed_arms
        for turn in arms[name]["turns"]
    )
    clean_env_all = all(
        arms[name]["state"].get("clean_env") is True for name in executed_arms
    )
    no_native_executable = bool(
        native_guard.get("optional_platform_packages_present") == []
        and native_guard.get("native_executable_permitted") is False
        and package.get("optional_native_package_present") is False
        and no_external_copilot
    )
    entry_pinned = bool(
        entry_info.get("pinned_digest_match") is True
        and entry_info.get("file") in ENTRY_SPECS
        and entry_info.get("sha256")
        == probe.EXPECTED_HASHES[entry_info.get("file", "")]
        and package.get("files", {})
        .get(entry_info.get("file"), {})
        .get("sha256")
        == entry_info.get("sha256")
    )
    host_runtime_report = dict(host_runtime)
    host_runtime_report["libnode_basenames"] = sorted(
        {
            basename
            for name in executed_arms
            for turn in arms[name]["turns"]
            for basename in turn["proc_proof"].get("libnode_basenames", [])
        }
    )
    host_runtime_valid = bool(
        isinstance(host_runtime_report.get("node_major"), int)
        and host_runtime_report.get("node_major", 0)
        >= (24 if entry_info.get("kind") == "loader" else 0)
    )
    no_tool_executions = no_tool_blocks and no_permission_grants and all(
        turn["workdir_unchanged"] and not turn["login_prompt_seen"]
        for name in executed_arms
        for turn in arms[name]["turns"]
    )
    comparison_complete = set(ARM_ORDER) <= set(executed_arms) and not skipped_arms
    all_requested_completed = all(
        name in executed_arms for name in requested_arms
    ) and not skipped_arms

    checks = {
        "all_executed_arms_clean_exit": all_exit_zero,
        "all_executed_arms_exit_equal": all_exit_same,
        "stdout_exact_equal_across_arms": all_stdout_same,
        "stdout_exact_matches_expected": per_turn_expected_match,
        "residual_stderr_exact_equal_across_arms": all_residual_same,
        "residual_stderr_empty": all(
            arms[name]["all_stderr_residual_empty"] for name in executed_arms
        ),
        "request_metadata_equal_across_arms": request_signatures_same,
        "three_requests_per_arm": all_three_requests,
        "request_markers_and_linked_history_verified": all_requests_valid,
        "no_tool_executions": no_tool_executions,
        "no_permission_grants": no_permission_grants,
        "no_login_or_credentials": no_login and no_credentials,
        "selector_markers_and_numeric_stats_valid": all_markers and all_stats_valid,
        "process_maps_verified": all_maps_valid,
        "no_external_copilot_binary": no_external_copilot,
        "native_executable_never_permitted": no_native_executable,
        "entry_pinned_digest": entry_pinned,
        "host_runtime_verified": host_runtime_valid,
        "clean_child_environment": clean_env_all,
        "empty_disposable_home_work_per_arm": homes_clean,
        "log_markers_verified": logs_valid,
        "source_hashes_unchanged": all_source_unchanged,
        "artifact_hashes_unchanged": all_artifacts_unchanged,
        "network_loopback_only": network.get("interfaces") == ["lo"]
        and network.get("default_route_present") is False
        and network.get("loopback_connect") == "allowed"
        and network.get("external_connect") == "denied"
        and network.get("credentials_in_child_env") is False,
    }
    if not all(checks.values()):
        for key, value in checks.items():
            if not value:
                issues.append(f"check failed: {key}")

    report = {
        "schema": "ozma.conversation.verify/1",
        "research": "linked noninteractive Copilot 1.0.63 conversation verification",
        "scope": (
            "Private user/network namespace verification of unchanged official "
            f"@github/copilot@1.0.63 {entry_info['file']} with a synthetic "
            "Anthropic Messages loopback model; no sibling files, package "
            "files or probe PTY work were edited."
        ),
        "entry": entry_info,
        "host_runtime": host_runtime_report,
        "native_executable_guard": {
            **native_guard,
            "all_process_executables_embedded_host": no_external_copilot,
        },
        "package": package,
        "artifacts": artifacts,
        "network": network,
        "conversation": {
            "turns": TURNS,
            "transport": (
                "three separate noninteractive -p processes sharing one fresh "
                "disposable HOME, linked with documented --session-id/--resume"
            ),
            "session_linking": [
                "--session-id sets UUID for new session",
                "--resume resumes that session ID",
                "--session-id resumes existing session ID",
            ],
            "documented_session_id_resume_used": True,
            "synthetic_markers": {"prompts": PROMPTS, "replies": REPLIES},
            "model": MODEL,
            "provider_base_url": "synthetic loopback HTTP 127.0.0.1 ephemeral port",
            "expected_stdout_per_turn": REPLIES,
            "tool_permission_flags_passed": False,
            "tool_executions_observed": not no_tool_executions,
            "no_credentials_or_login": no_login and no_credentials,
            "request_auth_headers": [],
        },
        "arms_requested": requested_arms,
        "arms_executed": executed_arms,
        "arms_skipped": skipped_arms,
        "comparison_complete": comparison_complete,
        "all_requested_arms_completed": all_requested_completed,
        "provider_requests_per_arm": provider_requests_per_arm,
        "checks": checks,
        "requirements": {
            "three_linked_prompts_per_arm": all_three_requests,
            "documented_session_id_resume_used": True,
            "request_markers_verified": all_requests_valid,
            "no_tool_executions": no_tool_executions,
            "exact_outputs": per_turn_expected_match and all_stdout_same,
            "clean_exits": all_exit_zero,
            "source_hashes_unchanged": all_source_unchanged,
            "artifact_hashes_unchanged": all_artifacts_unchanged,
            "process_maps_verified": all_maps_valid,
            "numeric_stats_verified": all_markers and all_stats_valid,
            "no_external_copilot_binary": no_external_copilot,
            "no_native_executable": no_native_executable,
            "entry_digest_verified": entry_pinned,
            "host_runtime_verified": host_runtime_valid,
            "clean_child_environment": clean_env_all,
            "synthetic_loopback_model_used": True,
            "empty_disposable_home_per_arm": homes_clean,
            "no_credentials_or_login": no_login and no_credentials,
            "network_loopback_only": bool(checks["network_loopback_only"]),
        },
        "arms": {name: arms[name] for name in executed_arms},
        "issues": sorted(set(issues)),
        "limits": list(LIMITS),
    }
    return report


def validate_report(report: dict) -> list[str]:
    errors: list[str] = []
    if report.get("schema") != "ozma.conversation.verify/1":
        errors.append("unexpected schema")
    is_new_report = "entry" in report
    entry_file = "index.js"
    if is_new_report:
        entry = report.get("entry", {})
        if not isinstance(entry, dict):
            errors.append("entry descriptor invalid")
            entry = {}
        entry_file = entry.get("file", "")
        if entry_file not in ENTRY_SPECS:
            errors.append("entry file is not pinned index.js or npm-loader.js")
        else:
            spec = ENTRY_SPECS[entry_file]
            if entry.get("sha256") != spec["sha256"]:
                errors.append(f"entry digest mismatch: {entry_file}")
            if entry.get("expected_sha256") != spec["sha256"]:
                errors.append(f"entry expected digest mismatch: {entry_file}")
            if entry.get("bytes") != spec["bytes"]:
                errors.append(f"entry size mismatch: {entry_file}")
            if entry.get("kind") != spec["kind"]:
                errors.append(f"entry kind mismatch: {entry_file}")
            if entry.get("pinned_digest_match") is not True:
                errors.append(f"entry pinned digest flag false: {entry_file}")
        host_runtime = report.get("host_runtime", {})
        if not isinstance(host_runtime, dict):
            errors.append("host_runtime invalid")
            host_runtime = {}
        node_major = host_runtime.get("node_major")
        if type(node_major) is not int:
            errors.append("host_runtime node_major invalid")
        elif entry_file == "npm-loader.js" and node_major < 24:
            errors.append("npm-loader.js requires embedded Node major >= 24")
        if host_runtime.get("node_version") != host_runtime.get(
            "embedded_node_version"
        ):
            errors.append("host_runtime node_version mismatch")
        libnodes = host_runtime.get("libnode_basenames")
        if not isinstance(libnodes, list) or not any(
            str(name).startswith("libnode.so.") for name in libnodes
        ):
            errors.append("host_runtime libnode mapping missing")
        guard = report.get("native_executable_guard", {})
        if not isinstance(guard, dict):
            errors.append("native_executable_guard invalid")
            guard = {}
        if guard.get("optional_platform_packages_present") != []:
            errors.append("optional native platform packages present")
        if guard.get("native_executable_permitted") is not False:
            errors.append("native executable permitted")
        if guard.get("all_process_executables_embedded_host") is not True:
            errors.append("process executables not embedded host only")
        native_req = report.get("requirements", {}).get("no_native_executable")
        if native_req is not True:
            errors.append("no_native_executable requirement missing")
        if report.get("requirements", {}).get("clean_child_environment") is not True:
            errors.append("clean_child_environment requirement missing")
    package = report.get("package", {})
    if package.get("version") != probe.EXPECTED_VERSION:
        errors.append("unexpected package version")
    if package.get("commit") != probe.EXPECTED_COMMIT:
        errors.append("unexpected package commit")
    if package.get("unchanged") is not True:
        errors.append("package unchanged is not true")
    for name, expected in probe.EXPECTED_HASHES.items():
        if package.get("files", {}).get(name, {}).get("sha256") != expected:
            errors.append(f"package hash mismatch: {name}")
    if package.get("package_tree_sha256_before") != package.get(
        "package_tree_sha256_after"
    ):
        errors.append("package tree hash changed")
    if package.get("optional_native_package_present") is not False:
        errors.append("optional native package present")
    if is_new_report and entry_file in package.get("files", {}):
        if package["files"][entry_file].get("sha256") != ENTRY_SPECS[entry_file]["sha256"]:
            errors.append("package entry file digest mismatch")
    artifacts = report.get("artifacts", {})
    for name in ("host", "preload", "addon"):
        if artifacts.get(name, {}).get("unchanged") is not True:
            errors.append(f"artifact unchanged false: {name}")
    network = report.get("network", {})
    if network.get("interfaces") != ["lo"]:
        errors.append("network interfaces are not loopback-only")
    if network.get("default_route_present") is not False:
        errors.append("default route present")
    if network.get("loopback_connect") != "allowed":
        errors.append("loopback connect not allowed")
    if network.get("external_connect") != "denied":
        errors.append("external connect not denied")
    if network.get("credentials_in_child_env") is not False:
        errors.append("credentials in child env")
    conv = report.get("conversation", {})
    if conv.get("turns") != TURNS:
        errors.append("conversation turn count mismatch")
    if conv.get("documented_session_id_resume_used") is not True:
        errors.append("documented session linking not recorded")
    if conv.get("tool_executions_observed") is not False:
        errors.append("tool executions observed flag not false")
    if conv.get("no_credentials_or_login") is not True:
        errors.append("credentials/login check not true")
    executed = report.get("arms_executed", [])
    if not executed:
        errors.append("no arms executed")
    arms = report.get("arms", {})
    if set(executed) != set(arms):
        errors.append("arms_executed does not match arms report")
    for name in executed:
        if name not in ARM_SPECS:
            errors.append(f"unknown arm reported: {name}")
            continue
        spec = ARM_SPECS[name]
        arm = arms[name]
        if arm.get("selector_used") is not spec["selector"]:
            errors.append(f"{name}: selector_used mismatch")
        if arm.get("selector_flags") != spec["flags"]:
            errors.append(f"{name}: selector_flags mismatch")
        if arm.get("provider_requests_total") != TURNS:
            errors.append(f"{name}: provider_requests_total != {TURNS}")
        for key in (
            "all_clean_exit",
            "all_stdout_exact",
            "all_stderr_residual_empty",
            "all_request_markers_valid",
            "all_tool_blocks_absent",
            "all_linked_history_complete",
            "all_process_maps_valid",
            "all_markers_valid",
            "all_stats_numeric_valid",
        ):
            if arm.get(key) is not True:
                errors.append(f"{name}: {key} is not true")
        turns = arm.get("turns", [])
        if len(turns) != TURNS:
            errors.append(f"{name}: turn count mismatch")
            continue
        for index, turn in enumerate(turns):
            number = index + 1
            if turn.get("turn") != number:
                errors.append(f"{name} turn {number}: turn index mismatch")
            if turn.get("exit_status") != 0 or turn.get("clean_exit") is not True:
                errors.append(f"{name} turn {number}: non-zero exit")
            if turn.get("stdout_matches_expected") is not True:
                errors.append(f"{name} turn {number}: stdout not exact")
            if turn.get("stdout_sha256") != probe.sha256_bytes(
                EXPECTED_STDOUT[index]
            ):
                errors.append(f"{name} turn {number}: stdout hash mismatch")
            if (
                turn.get("stderr_residual_empty") is not True
                or turn.get("stderr_residual_bytes") != 0
            ):
                errors.append(f"{name} turn {number}: residual stderr present")
            if turn.get("markers_valid") is not True:
                errors.append(f"{name} turn {number}: marker contract invalid")
            if turn.get("stats_numeric_valid") is not True:
                errors.append(f"{name} turn {number}: stats contract invalid")
            if turn.get("login_prompt_seen") is not False:
                errors.append(f"{name} turn {number}: login prompt seen")
            if turn.get("permission_flags_passed"):
                errors.append(f"{name} turn {number}: permission flags passed")
            if turn.get("workdir_unchanged") is not True:
                errors.append(f"{name} turn {number}: workdir changed")
            request = turn.get("request", {})
            if request.get("request_count_this_turn") != 1:
                errors.append(f"{name} turn {number}: request count mismatch")
            if request.get("valid") is not True:
                errors.append(f"{name} turn {number}: request invalid")
            if (
                request.get("method") != "POST"
                or request.get("path") != "/v1/messages"
                or request.get("model") != MODEL
                or request.get("stream") is not True
            ):
                errors.append(f"{name} turn {number}: provider request shape invalid")
            if request.get("messages") != 2 * number - 1:
                errors.append(f"{name} turn {number}: message count invalid")
            if request.get("prompt_markers_present") != list(range(1, number + 1)):
                errors.append(f"{name} turn {number}: prompt markers invalid")
            if request.get("reply_markers_present") != list(range(1, number)):
                errors.append(f"{name} turn {number}: reply markers invalid")
            if (
                request.get("tool_use_blocks") != 0
                or request.get("tool_result_blocks") != 0
            ):
                errors.append(f"{name} turn {number}: tool blocks present")
            if request.get("auth_headers"):
                errors.append(f"{name} turn {number}: auth headers present")
            if spec["selector"]:
                if turn.get("selection") != {
                    "selected": spec["expect_selected"],
                    "reason": spec["expect_reason"],
                }:
                    errors.append(f"{name} turn {number}: selection mismatch")
            elif turn.get("selection") is not None:
                errors.append(f"{name} turn {number}: unexpected selection marker")
            if spec["expect_stats"]:
                if is_new_report or "stats_lines" in turn:
                    stats_lines = turn.get("stats_lines", [])
                    if not isinstance(stats_lines, list):
                        errors.append(f"{name} turn {number}: stats_lines invalid")
                        stats_lines = []
                    line_errors = validate_stats_lines(stats_lines, entry_file, True)
                    for line_error in line_errors:
                        errors.append(f"{name} turn {number}: {line_error}")
                    if turn.get("stats_line_count") != len(stats_lines):
                        errors.append(f"{name} turn {number}: stats_line_count mismatch")
                    if len(stats_lines) == 1:
                        expected_stats = stats_lines[0]
                    else:
                        expected_stats = aggregate_stats(stats_lines)
                    if turn.get("stats") != expected_stats:
                        errors.append(f"{name} turn {number}: stats summary mismatch")
                    if turn.get("stats_aggregate") != aggregate_stats(stats_lines):
                        errors.append(f"{name} turn {number}: stats aggregate mismatch")
                else:
                    stats = turn.get("stats")
                    if validate_stats_object(stats):
                        errors.append(f"{name} turn {number}: invalid numeric stats")
                    if entry_file == "npm-loader.js":
                        errors.append(
                            f"{name} turn {number}: loader stats_lines missing"
                        )
            else:
                if turn.get("stats") is not None:
                    errors.append(f"{name} turn {number}: unexpected stats")
                if turn.get("stats_lines"):
                    errors.append(f"{name} turn {number}: unexpected stats lines")
            proof = turn.get("proc_proof", {})
            if proof.get("process_count", 0) < 1:
                errors.append(f"{name} turn {number}: process count invalid")
            for key in (
                "all_executables_same_as_ozma_js",
                "all_exe_hashes_match_ozma_js",
                "libnode_mapped",
            ):
                if proof.get(key) is not True:
                    errors.append(f"{name} turn {number}: proc_proof {key} false")
            if (
                proof.get("external_copilot_binary_seen") is not False
                or proof.get("native_copilot_mappings") != 0
            ):
                errors.append(f"{name} turn {number}: external copilot process seen")
            maps = turn.get("process_maps", {})
            if maps.get("addon_mapped") is not spec["expect_addon"]:
                errors.append(f"{name} turn {number}: addon mapping mismatch")
            if maps.get("preload_required_arg_present") is not (
                spec["expect_selected"] is True
            ):
                errors.append(f"{name} turn {number}: preload arg mismatch")
            if maps.get("optimize_for_size_arg_present") is not spec["expect_low_memory"]:
                errors.append(f"{name} turn {number}: optimize-for-size mismatch")
            if maps.get("entry_arg_present") is not True:
                errors.append(f"{name} turn {number}: entry argument missing")
            if maps.get("permission_grant_flags_present") is not False:
                errors.append(f"{name} turn {number}: permission flags in cmdline")
            if is_new_report and maps.get("native_executable_cmdline_seen") is not False:
                errors.append(f"{name} turn {number}: native executable in cmdline")
            elif maps.get("native_executable_cmdline_seen") is True:
                errors.append(f"{name} turn {number}: native executable in cmdline")
        if spec["expect_stats"]:
            totals = arm.get("stats_totals") or {}
            if validate_stats_object(
                {
                    "native_calls": totals.get("native_calls"),
                    "fallback_calls": totals.get("fallback_calls"),
                    "peak_scratch_bytes": totals.get("peak_scratch_bytes_max"),
                }
            ):
                errors.append(f"{name}: invalid stats totals")
            if not isinstance(totals.get("native_calls"), int) or totals.get(
                "native_calls", 0
            ) <= 0:
                errors.append(f"{name}: zero native calls")
        elif arm.get("stats_totals") is not None:
            errors.append(f"{name}: unexpected stats totals")
        state = arm.get("state", {})
        if state.get("home_initially_empty") is not True:
            errors.append(f"{name}: home not initially empty")
        if state.get("work_initially_empty") is not True:
            errors.append(f"{name}: work not initially empty")
        if state.get("trusted_folder_persisted") is not False:
            errors.append(f"{name}: trusted folder persisted")
        if state.get("workdir_unchanged") is not True:
            errors.append(f"{name}: workdir changed")
        if state.get("disposable_cleaned") is not True:
            errors.append(f"{name}: disposable not cleaned")
        if state.get("login_prompt_seen") is not False:
            errors.append(f"{name}: login prompt seen")
        if state.get("credentials_in_child_env") is not False:
            errors.append(f"{name}: credentials in child env")
        if state.get("permission_grants_passed") is not False:
            errors.append(f"{name}: permission grants passed")
        if is_new_report or "clean_env" in state:
            if state.get("clean_env") is not True:
                errors.append(f"{name}: child environment not clean")
            env_state = state.get("environment", {})
            if not isinstance(env_state, dict):
                errors.append(f"{name}: environment report invalid")
            else:
                if env_state.get("clean") is not True:
                    errors.append(f"{name}: environment clean flag false")
                if env_state.get("expected_keys_only") is not True:
                    errors.append(f"{name}: unexpected environment keys")
                if env_state.get("ambient_env_forwarded") is not False:
                    errors.append(f"{name}: ambient env forwarded")
                if env_state.get("credential_env_keys_present"):
                    errors.append(f"{name}: credentials in environment")
                if env_state.get("forbidden_keys_present"):
                    errors.append(f"{name}: forbidden environment keys")
        markers = state.get("log_markers", {})
        if markers.get("offline_mode_logged") is not True:
            errors.append(f"{name}: offline log marker missing")
        if markers.get("custom_provider_anthropic_logged") is not True:
            errors.append(f"{name}: custom provider log marker missing")
        if markers.get("github_login_logged") is not False:
            errors.append(f"{name}: github login logged")
        if arm.get("issues"):
            errors.append(f"{name}: arm issues present")
        if "stats_line_counts" in arm:
            counts = arm.get("stats_line_counts")
            if not isinstance(counts, list) or len(counts) != TURNS:
                errors.append(f"{name}: stats_line_counts invalid")
            elif sum(counts) != arm.get("stats_records_total"):
                errors.append(f"{name}: stats_records_total mismatch")
            elif arm.get("multiple_stats_lines_observed") != any(
                count > 1 for count in counts
            ):
                errors.append(f"{name}: multiple_stats_lines_observed mismatch")
            elif any(count < 0 for count in counts):
                errors.append(f"{name}: negative stats line count")
    skipped = report.get("arms_skipped", {})
    if any(name not in SELECTOR_ARMS for name in skipped):
        errors.append("unexpected skipped arm")
    for key, value in report.get("checks", {}).items():
        if value is not True:
            errors.append(f"check failed: {key}")
    for key, value in report.get("requirements", {}).items():
        if value is not True:
            errors.append(f"requirement failed: {key}")
    if is_new_report:
        for key in (
            "native_executable_never_permitted",
            "entry_pinned_digest",
            "host_runtime_verified",
            "clean_child_environment",
        ):
            if report.get("checks", {}).get(key) is not True:
                errors.append(f"new check missing or false: {key}")
    if report.get("issues"):
        errors.append("report issues present")
    if not report.get("limits"):
        errors.append("limits missing")
    if set(executed) == set(ARM_ORDER):
        if report.get("comparison_complete") is not True:
            errors.append("all arms executed but comparison_complete false")
        if skipped:
            errors.append("all arms executed but arms skipped")
    if report.get("comparison_complete") is True and set(executed) != set(ARM_ORDER):
        errors.append("comparison_complete true without all arms")
    return errors


def parse_args(argv: list[str]):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=DEFAULT_HOST)
    parser.add_argument("--preload", type=Path, default=DEFAULT_PRELOAD)
    parser.add_argument("--addon", type=Path, default=DEFAULT_ADDON)
    parser.add_argument("--selector", type=Path, default=DEFAULT_SELECTOR)
    parser.add_argument("--entry", type=Path, default=DEFAULT_ENTRY)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument(
        "--arms",
        default=None,
        help="comma-separated arms or 'all' (default: all when selector exists, else direct)",
    )
    parser.add_argument(
        "--direct-only", action="store_true", help="run only the direct embedded host arm"
    )
    parser.add_argument("--timeout", type=float, default=75.0)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    args = parse_args(sys.argv[1:] if argv is None else argv)
    network = probe.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0

    requested = resolve_arm_names(args.arms, args.direct_only)
    entry = args.entry.resolve(strict=True)
    package_root = entry.parent
    entry_info = entry_spec_for(entry, package_root)
    native_packages = optional_native_package_paths(package_root)
    if native_packages:
        raise SystemExit(
            "optional native platform package present; refusing native executable path"
        )
    host = args.host.resolve(strict=True)
    preload = args.preload.resolve(strict=True)
    addon = args.addon.resolve(strict=True)
    node_version = probe.runtime_version(host)
    match = re.match(r"v?(\d+)\.", node_version)
    if not match:
        raise SystemExit("unexpected embedded host runtime version")
    node_major = int(match.group(1))
    if entry_info["kind"] == "loader" and node_major < 24:
        raise SystemExit("npm-loader.js requires embedded Node 24 or higher")
    host_runtime = {
        "node_version": node_version,
        "embedded_node_version": node_version,
        "node_major": node_major,
        "entry_requires_node_major": entry_info["requires_node_major"],
    }
    native_guard = {
        "optional_platform_packages_present": native_packages,
        "optional_native_package_present": bool(native_packages),
        "native_executable_permitted": False,
        "loader_native_branch_disabled": entry_info["kind"] != "loader"
        or not native_packages,
    }
    selector_requested = [name for name in requested if name in SELECTOR_ARMS]
    skipped: dict[str, str] = {}
    executed_arms_requested = list(requested)
    selector_path: Path | None = None
    if selector_requested:
        candidate = args.selector
        if not candidate.is_file():
            explicit = args.arms is not None and args.arms.strip().lower() != "all"
            if explicit:
                raise SystemExit("selector binary not found for explicit selector arm")
            skipped.update({name: "selector_missing" for name in selector_requested})
            executed_arms_requested = [
                name for name in requested if name not in SELECTOR_ARMS
            ]
            if not executed_arms_requested:
                raise SystemExit("no runnable arms: selector missing")
        else:
            selector_path = candidate.resolve(strict=True)

    paths = {
        "host": host,
        "preload": preload,
        "addon": addon,
        "entry": entry,
    }
    if selector_path is not None:
        paths["selector"] = selector_path

    package_before = package_snapshot(package_root, entry, entry_info)
    artifact_names = ["host", "preload", "addon"]
    if selector_path is not None:
        artifact_names.append("selector")
    artifacts_before = artifact_snapshot({name: paths[name] for name in artifact_names})

    arms: dict[str, dict] = {}
    raw: dict[str, dict] = {}
    issues: list[str] = []
    for name in executed_arms_requested:
        arm_report, arm_raw = run_arm(name, paths, args.timeout, entry_info)
        arms[name] = arm_report
        raw[name] = arm_raw
        issues.extend(f"{name}: {item}" for item in arm_report["issues"])

    package_after = package_snapshot(package_root, entry, entry_info)
    artifacts_after = artifact_snapshot({name: paths[name] for name in artifact_names})

    report = build_report(
        package_before,
        package_after,
        artifacts_before,
        artifacts_after,
        network,
        requested,
        executed_arms_requested,
        skipped,
        arms,
        raw,
        issues,
        entry_info,
        host_runtime,
        native_guard,
    )
    validation_errors = validate_report(report)
    if validation_errors:
        report["issues"] = sorted(set(report["issues"] + validation_errors))
    args.output.parent.mkdir(parents=True, exist_ok=True)
    rendered = json.dumps(report, indent=2, sort_keys=True) + "\n"
    args.output.write_text(rendered, encoding="utf-8")
    print(rendered, end="")
    if report["issues"]:
        for issue in report["issues"]:
            print(f"FAIL: {issue}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
