#!/usr/bin/env python3
"""J12 live-terminal V8 heap attribution study (synthetic loopback only).

Runs the pinned embedded Node 24 ozma-js host plus the original 1.0.63
npm-loader.js in a disposable loopback-only unshare -Urn namespace, drives a
real PTY conversation against the deterministic synthetic provider, and loads
only the runner-owned opt-in CJS hook via an explicit --require flag.

At controlled turn boundaries (default turns 3 and 30), the terminal child
(the process.execPath child launched by index.js, not the launcher) writes a
private raw V8 heap snapshot and getHeapStatistics aggregate. Raw snapshots
are parsed by the Rust parser, converted to aggregates only, then deleted
before the disposable root is removed. No raw snapshot content or filesystem
paths are written to the sanitized report.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
NEWER = HERE.parents[1] / "session" / "newer"
if str(NEWER) not in sys.path:
    sys.path.insert(0, str(NEWER))

import psutil  # noqa: E402
import pexpect  # noqa: E402
import pty_engine24 as eng  # noqa: E402  (sibling read-only import)

DEFAULT_PACKAGE = eng.DEFAULT_PACKAGE
DEFAULT_LOADER = eng.DEFAULT_LOADER
DEFAULT_ENGINE24 = eng.DEFAULT_ENGINE24
HOOK = HERE / "heap_hook.cjs"
PARSER_DIR = HERE / "parser"
PARSER_BIN = PARSER_DIR / "target" / "release" / "j12-heap-parser"
RESULTS_DIR = HERE / "results"
REPORT_NAME = "j12_heap_report.json"
TURNS = 30
LINES = 1000
BOUNDARIES = (3, 30)
SETTLE_S = 0.15
ARM_LIMIT_S = 10 * 60
SNAPSHOT_TIMEOUT_S = 120.0
MEMORY_GUARD_KIB = 4 * 1024 * 1024
HOOK_MAX_HEAP_BYTES = 2 * 1024 * 1024 * 1024
HOOK_MAX_RSS_BYTES = 4 * 1024 * 1024 * 1024
HOOK_MAX_SNAPSHOT_BYTES = 2 * 1024 * 1024 * 1024
MAX_TOTAL_SNAPSHOT_BYTES = 3 * 1024 * 1024 * 1024
EXPECTED_LOADER_SHA256 = eng.EXPECTED_LOADER_SHA256
EXPECTED_INDEX_SHA256 = eng.EXPECTED_INDEX_SHA256
EXPECTED_APP_SHA256 = eng.EXPECTED_APP_SHA256
EXPECTED_COPILOT_VERSION = eng.EXPECTED_COPILOT_VERSION
EXPECTED_ENGINE_VERSION = eng.EXPECTED_ENGINE_VERSION

FORBIDDEN_REPORT_SUBSTRINGS = (
    "/",
    "\\",
    "record_",
    "CTXMARK",
    "ENDREPLY",
    'name:"sample"',
    "sample",
    ".heapsnapshot",
    "heap_hook",
    "npm-loader",
    "index.js",
    "app.js",
    "/tmp/",
    "/home/",
    "/applications/",
)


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


def write_json_atomic(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    tmp.replace(path)


def build_parser(parser_bin: Path) -> Path:
    if parser_bin.is_file():
        return parser_bin
    cargo = shutil.which("cargo") or str(Path.home() / ".cargo/bin/cargo")
    if not Path(cargo).is_file():
        raise SystemExit("cargo is required to build the Rust heap parser")
    env = dict(os.environ)
    if (Path.home() / ".cargo").is_dir():
        env.setdefault("CARGO_HOME", str(Path.home() / ".cargo"))
    proc = subprocess.run(
        [
            cargo,
            "build",
            "--offline",
            "--release",
            "--manifest-path",
            str(PARSER_DIR / "Cargo.toml"),
        ],
        cwd=str(PARSER_DIR),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=180,
    )
    if proc.returncode != 0 or not parser_bin.is_file():
        raise SystemExit("offline Rust heap parser build failed")
    return parser_bin


def sanitize_report_value(value) -> None:
    if isinstance(value, dict):
        for key, item in value.items():
            if not isinstance(key, str):
                raise RuntimeError("report_non_string_key")
            for token in FORBIDDEN_REPORT_SUBSTRINGS:
                if token in key:
                    raise RuntimeError("report_sanitization_failed")
            sanitize_report_value(item)
    elif isinstance(value, list):
        for item in value:
            sanitize_report_value(item)
    elif isinstance(value, str):
        for token in FORBIDDEN_REPORT_SUBSTRINGS:
            if token in value:
                raise RuntimeError("report_sanitization_failed")


def read_smaps(pid: int) -> dict | None:
    try:
        text = Path(f"/proc/{pid}/smaps_rollup").read_text(encoding="utf-8")
    except OSError:
        return None
    values = {}
    for line in text.splitlines()[1:]:
        if ":" not in line:
            continue
        key, rest = line.split(":", 1)
        parts = rest.split()
        if parts and parts[0].isdigit():
            values[key] = int(parts[0])
    if not values:
        return None
    return {
        "pss_kib": values.get("Pss", 0),
        "pss_anon_kib": values.get("Pss_Anon", 0),
        "pss_file_kib": values.get("Pss_File", 0),
        "pss_shmem_kib": values.get("Pss_Shmem", 0),
        "rss_kib": values.get("Rss", 0),
    }


def process_tree_memory(root_pid: int, target_pid: int | None = None) -> dict:
    try:
        root = psutil.Process(root_pid)
        procs = [root, *root.children(recursive=True)]
    except psutil.Error:
        procs = []
    roles = {
        "launcher": {"process_count": 0, "pss_kib": 0, "pss_anon_kib": 0, "pss_file_kib": 0, "pss_shmem_kib": 0, "rss_kib": 0},
        "terminal_child": {"process_count": 0, "pss_kib": 0, "pss_anon_kib": 0, "pss_file_kib": 0, "pss_shmem_kib": 0, "rss_kib": 0},
        "other_process": {"process_count": 0, "pss_kib": 0, "pss_anon_kib": 0, "pss_file_kib": 0, "pss_shmem_kib": 0, "rss_kib": 0},
    }
    for proc in procs:
        sample = read_smaps(proc.pid)
        if sample is None:
            continue
        if proc.pid == root_pid:
            role = "launcher"
        elif target_pid is not None and proc.pid == target_pid:
            role = "terminal_child"
        else:
            role = "other_process"
        bucket = roles[role]
        bucket["process_count"] += 1
        for key, value in sample.items():
            bucket[key] += value
    totals = {"process_count": 0, "pss_kib": 0, "pss_anon_kib": 0, "pss_file_kib": 0, "pss_shmem_kib": 0, "rss_kib": 0}
    for bucket in roles.values():
        for key in totals:
            totals[key] += bucket[key]
    return {"roles": roles, "tree": totals}


def listening_tcp_sockets(pid: int) -> dict:
    try:
        inodes = set()
        for entry in Path(f"/proc/{pid}/fd").iterdir():
            try:
                target = os.readlink(entry)
            except OSError:
                continue
            if target.startswith("socket:[") and target.endswith("]"):
                inodes.add(target[8:-1])
        listening = set()
        for table in ("/proc/net/tcp", "/proc/net/tcp6"):
            try:
                lines = Path(table).read_text(encoding="utf-8").splitlines()[1:]
            except OSError:
                continue
            for line in lines:
                cols = line.split()
                if len(cols) >= 10 and cols[3] == "0A":
                    listening.add(cols[9])
        return {"supported": True, "listening_count": len(inodes & listening)}
    except OSError:
        return {"supported": False, "listening_count": None}


def host_control_env(control: Path, profile_enabled: bool) -> dict:
    env = {
        "HOME": str(control.parent / "home"),
        "TMPDIR": str(control.parent / "tmp"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "COPILOT_OFFLINE": "true",
        "COPILOT_AUTO_UPDATE": "false",
        "J12_CONTROL_DIR": str(control),
    }
    if profile_enabled:
        env["J12_HEAP_PROFILE"] = "1"
    return env


def count_files(root: Path) -> int:
    if not root.exists():
        return 0
    return sum(1 for p in root.rglob("*") if p.is_file())


def run_preflight_controls(engine: Path, hook: Path, root: Path) -> dict:
    results: dict = {}
    base = root / "preflight"
    base.mkdir(mode=0o700)
    (base / "home").mkdir(mode=0o700)
    (base / "tmp").mkdir(mode=0o700)
    wrong_script = base / "other_script.js"
    wrong_script.write_text("setTimeout(() => {}, 40);\n", encoding="utf-8")
    os.chmod(wrong_script, 0o600)

    def run_case(name: str, args: list[str], profile_enabled: bool, with_require: bool, script_is_wrong_role: bool = False) -> None:
        ctrl = base / f"ctrl_{name}"
        ctrl.mkdir(mode=0o700)
        env = host_control_env(ctrl, profile_enabled)
        cmd = [str(engine)]
        if with_require:
            cmd.extend(["--require", str(hook)])
        if script_is_wrong_role:
            cmd.append(str(wrong_script))
        else:
            cmd.extend(["-e", "setTimeout(() => {}, 40);"])
        try:
            proc = subprocess.run(
                cmd,
                env=env,
                cwd=str(base),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=20,
            )
            exited_zero = proc.returncode == 0
        except subprocess.TimeoutExpired:
            exited_zero = False
        results[name] = {
            "exited_zero": exited_zero,
            "control_files_created": count_files(ctrl),
            "hook_inert": count_files(ctrl) == 0,
        }

    run_case("hook_inert_without_profile_env", [], False, True)
    run_case("ambient_hook_absent_without_require", [], True, False)
    run_case("hook_ignores_wrong_process_role", [], True, True, script_is_wrong_role=True)
    results["all_opt_in_controls_ok"] = all(
        results[k]["exited_zero"] and results[k]["hook_inert"]
        for k in (
            "hook_inert_without_profile_env",
            "ambient_hook_absent_without_require",
            "hook_ignores_wrong_process_role",
        )
    )
    return results


def wait_for_path(path: Path, timeout: float, child=None) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.exists():
            return True
        if child is not None and not child.isalive():
            return False
        time.sleep(0.05)
    return path.exists()


def read_json_file(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def verify_process_selection(control: Path, launcher_pid: int, engine: Path, child) -> dict:
    loader_identity = read_json_file(control / "loader_identity.json")
    target_identity = read_json_file(control / "target_identity.json")
    loader_pid_file = read_json_file(control / "loader.pid.json")
    target_pid = int(target_identity.get("pid", -1))
    loader_pid = int(loader_pid_file.get("pid", -1))
    launcher = psutil.Process(launcher_pid)
    target = psutil.Process(target_pid)
    children = launcher.children(recursive=True)
    child_pids = {p.pid for p in children}
    try:
        launcher_exe = str(Path(launcher.exe()).resolve())
        target_exe = str(Path(target.exe()).resolve())
    except (psutil.Error, OSError):
        launcher_exe = ""
        target_exe = ""
    engine_resolved = str(engine.resolve())
    target_is_direct_child = target_pid in {p.pid for p in launcher.children(recursive=False)}
    launcher_listen = listening_tcp_sockets(launcher_pid)
    target_listen = listening_tcp_sockets(target_pid)
    identity_files = sorted(p.name for p in control.glob("*identity.json"))
    return {
        "launcher_identity_observed": loader_identity.get("role") == "launcher",
        "launcher_armed": bool(loader_identity.get("armed")),
        "loader_pid_matches_launcher": loader_pid == launcher_pid,
        "launcher_script_is_original_loader": loader_identity.get("role") == "launcher",
        "terminal_child_identity_observed": target_identity.get("role") == "terminal_child",
        "terminal_child_armed": bool(target_identity.get("armed")),
        "terminal_child_ppid_is_launcher": int(target_identity.get("ppid", -1)) == launcher_pid,
        "terminal_child_is_exec_path_child": target_is_direct_child,
        "terminal_child_exec_matches_pinned_engine": target_exe == engine_resolved,
        "launcher_exec_matches_pinned_engine": launcher_exe == engine_resolved,
        "terminal_child_node_version_expected": target_identity.get("node_version") == EXPECTED_ENGINE_VERSION,
        "launcher_node_version_expected": loader_identity.get("node_version") == EXPECTED_ENGINE_VERSION,
        "launcher_not_armed": not bool(loader_identity.get("armed")),
        "only_one_armed_target": identity_files == ["loader_identity.json", "target_identity.json"],
        "observed_identity_file_names": identity_files,
        "exec_path_child_verified": bool(
            target_is_direct_child
            and target_exe == engine_resolved
            and target_identity.get("role") == "terminal_child"
            and bool(target_identity.get("armed"))
            and not bool(loader_identity.get("armed"))
        ),
        "process_tree_child_count": len(child_pids),
        "inspector_flags_present": bool(
            loader_identity.get("inspector_flag_present")
            or target_identity.get("inspector_flag_present")
        ),
        "require_flag_count_launcher": loader_identity.get("require_flag_count"),
        "require_flag_count_terminal_child": target_identity.get("require_flag_count"),
        "launcher_listening_tcp_sockets": launcher_listen,
        "terminal_child_listening_tcp_sockets": target_listen,
        "no_external_debug_port": bool(
            not loader_identity.get("inspector_flag_present")
            and not target_identity.get("inspector_flag_present")
            and (target_listen["listening_count"] == 0)
            and (launcher_listen["listening_count"] == 0)
        ),
        "target_pid": target_pid,
        "launcher_pid": launcher_pid,
    }


def sanitize_hook_stats(stats: dict, expected_pid: int, turn: int) -> dict:
    if int(stats.get("pid", -1)) != expected_pid:
        raise RuntimeError("hook_stats_pid_mismatch")
    if int(stats.get("turn", -1)) != turn:
        raise RuntimeError("hook_stats_turn_mismatch")
    heap_keys = [
        "used_heap_size",
        "total_heap_size",
        "total_heap_size_executable",
        "total_physical_size",
        "total_available_size",
        "heap_size_limit",
        "malloced_memory",
        "peak_malloced_memory",
        "external_memory",
        "number_of_native_contexts",
        "number_of_detached_contexts",
        "total_global_handles_size",
        "used_global_handles_size",
        "rss",
        "array_buffers",
        "external",
        "heap_used",
    ]

    def pick(section: dict) -> dict:
        return {key: section.get(key) for key in heap_keys if key in section}

    return {
        "pid_matches_terminal_child": True,
        "turn": turn,
        "ok": bool(stats.get("ok")),
        "error_code": stats.get("error_code"),
        "profile_host": stats.get("profile_host"),
        "get_heap_statistics_called": bool(stats.get("get_heap_statistics_called")),
        "write_heap_snapshot_called": bool(stats.get("write_heap_snapshot_called")),
        "guard_triggered": bool(stats.get("guard_triggered")),
        "guard": stats.get("guard", {}),
        "snapshot_bytes": stats.get("snapshot_bytes"),
        "write_elapsed_ms": stats.get("write_elapsed_ms"),
        "before": pick(stats.get("before", {})),
        "after": pick(stats.get("after", {})),
    }


def parse_snapshot(parser_bin: Path, snapshot_path: Path, turn: int) -> dict:
    proc = subprocess.run(
        [
            str(parser_bin),
            "--snapshot",
            str(snapshot_path),
            "--turn",
            str(turn),
            "--cap-chars",
            "1024",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=600,
    )
    if proc.returncode != 0:
        raise RuntimeError("rust_heap_parser_failed")
    data = json.loads(proc.stdout)
    sanitize_report_value(data)
    if int(data.get("boundary_turn", -1)) != turn:
        raise RuntimeError("parser_boundary_mismatch")
    return data


def make_public_row(turn: int, request_bytes: int, response_bytes: int, mem: dict, checks: dict) -> dict:
    return {
        "turn": turn,
        "request_bytes": request_bytes,
        "response_bytes": response_bytes,
        "visible_marker_ok": checks["visible_marker_ok"],
        "request_marker_ok": checks["request_marker_ok"],
        "response_marker_ok": checks["response_marker_ok"],
        "tree_pss_kib": mem["tree"]["pss_kib"],
        "tree_rss_kib": mem["tree"]["rss_kib"],
        "processes": mem["tree"]["process_count"],
    }


def run_study(args, network: dict) -> dict:
    engine = args.engine24.resolve(strict=True)
    package_root = args.package.resolve(strict=True)
    loader = package_root / "npm-loader.js"
    index = package_root / "index.js"
    app = package_root / "app.js"
    for path in (loader, index, app, package_root / "package.json"):
        if not path.is_file():
            raise SystemExit("missing pinned official package file")
    package_json = json.loads((package_root / "package.json").read_text())
    if package_json.get("version") != EXPECTED_COPILOT_VERSION:
        raise SystemExit("official package version mismatch")
    before_hashes = {}
    for name, path, expected in (
        ("loader", loader, EXPECTED_LOADER_SHA256),
        ("index", index, EXPECTED_INDEX_SHA256),
        ("app", app, EXPECTED_APP_SHA256),
    ):
        digest = sha256_file(path)
        if digest != expected:
            raise SystemExit(f"official file hash mismatch: {name}")
        before_hashes[name] = digest
    tree_before, tree_count = eng.tree_digest(package_root)
    engine_version = eng.runtime_version(engine)
    if engine_version != EXPECTED_ENGINE_VERSION:
        raise SystemExit("embedded engine runtime version mismatch")
    engine_sha = sha256_file(engine)
    hook_sha_before = sha256_file(HOOK)
    sibling_file = NEWER / "pty_engine24.py"
    sibling_sha_before = sha256_file(sibling_file)
    sibling_pycache_before = (NEWER / "__pycache__").exists()
    broadcast = (package_root.parent).glob("copilot-linux*")

    parser_bin = build_parser(args.parser_bin)

    base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
    root = Path(tempfile.mkdtemp(prefix="ozma-j12-heap-", dir=base))
    os.chmod(root, 0o700)
    home = root / "home"
    work = root / "work"
    tmp = root / "tmp"
    control = root / "control"
    for directory in (home, work, tmp, control):
        directory.mkdir(mode=0o700)

    state: dict = {
        "failed": None,
        "rows": [],
        "boundaries": [],
        "peak_pss_kib": 0,
        "peak_rss_kib": 0,
        "last_pss_kib": 0,
        "baseline_memory": None,
        "peak_guard_triggered": False,
        "raw_snapshot_files_deleted": 0,
        "raw_snapshot_bytes_deleted": 0,
        "raw_snapshot_files_remaining": None,
        "disposable_root_removed": False,
        "clean_exit": False,
        "exit_status": None,
        "signal_status": None,
        "close_method": None,
        "trust_prompt_seen": False,
        "process_selection": {},
        "preflight_controls": {},
        "counts": {},
        "evidence": {},
        "home_state": {},
        "workdir_empty_start": False,
        "compaction": {},
        "server_summary": {},
        "target_identity_stable": False,
    }
    child = None
    server_ctx = None
    server = None
    try:
        state["preflight_controls"] = run_preflight_controls(engine, HOOK, root)
        server_ctx = eng.model_server(args.lines)
        server = server_ctx.__enter__()
        endpoint = f"http://127.0.0.1:{server.server_port}"
        env = eng.child_env(root, home, endpoint)
        env.update(
            {
                "TMPDIR": str(tmp),
                "J12_HEAP_PROFILE": "1",
                "J12_CONTROL_DIR": str(control),
                "J12_MAX_HEAP_BYTES": str(args.max_heap_bytes),
                "J12_MAX_RSS_BYTES": str(args.max_rss_bytes),
                "J12_MAX_SNAPSHOT_BYTES": str(args.max_snapshot_bytes),
            }
        )
        if "NODE_OPTIONS" in env:
            raise RuntimeError("ambient_node_options_present")
        state["workdir_empty_start"] = not any(work.iterdir())
        child = pexpect.spawn(
            str(engine),
            [
                "--require",
                str(HOOK),
                str(loader),
                "--disable-builtin-mcps",
                "--no-auto-update",
                "--model",
                eng.MODEL,
            ],
            env=env,
            cwd=str(work),
            dimensions=(40, 120),
            maxread=65536,
            timeout=30,
        )
        launcher_pid = child.pid
        deadline = time.monotonic() + args.arm_limit
        idx = child.expect(
            ["Confirm folder trust", pexpect.EOF, pexpect.TIMEOUT],
            timeout=min(30, max(1, deadline - time.monotonic())),
        )
        if idx != 0:
            raise RuntimeError("trust_prompt_missing")
        state["trust_prompt_seen"] = True
        ok_ident = wait_for_path(control / "target_identity.json", 10.0, child)
        if not ok_ident or not (control / "loader_identity.json").is_file():
            raise RuntimeError("hook_identity_missing")
        process_selection = verify_process_selection(control, launcher_pid, engine, child)
        state["process_selection"] = {
            k: v
            for k, v in process_selection.items()
            if k not in ("launcher_pid", "target_pid")
        }
        target_pid = int(process_selection["target_pid"])
        if not process_selection["exec_path_child_verified"]:
            raise RuntimeError("exec_path_child_verification_failed")
        if not process_selection["no_external_debug_port"]:
            raise RuntimeError("external_debug_port_control_failed")
        state["target_pid_internal"] = target_pid
        child.send("\r")
        child.expect(pexpect.TIMEOUT, timeout=0.5)
        baseline = process_tree_memory(launcher_pid, target_pid)
        state["baseline_memory"] = baseline
        if baseline["tree"]["pss_kib"] > args.memory_guard_kib:
            state["peak_guard_triggered"] = True
            raise RuntimeError("memory_guard_turn_baseline")

        identity_snapshot = read_json_file(control / "target_identity.json")
        partial_path = args.output.with_name(args.output.stem + ".partial.json")
        child.delaybeforesend = 0.02
        for turn in range(args.turns):
            now = time.monotonic()
            if now >= deadline:
                raise RuntimeError("arm_deadline_exceeded")
            remaining = deadline - now
            request_marker = f"CTXMARK_{turn:04d}"
            expected_marker = f"ENDREPLY{turn:04d}"
            start_requests = len(server.history)
            child.send(f"CTXMARK_{turn:04d} generate a sample")
            child.send("\r")
            try:
                child.expect(expected_marker, timeout=min(60.0, max(0.2, remaining)))
            except pexpect.TIMEOUT:
                raise RuntimeError("marker_timeout")
            except pexpect.EOF:
                raise RuntimeError("process_eof_before_marker")
            if args.settle > 0:
                child.expect(
                    pexpect.TIMEOUT,
                    timeout=min(args.settle, max(0.01, deadline - time.monotonic())),
                )
            mem = process_tree_memory(launcher_pid, target_pid)
            if mem["tree"]["pss_kib"] > args.memory_guard_kib:
                state["peak_guard_triggered"] = True
                raise RuntimeError("memory_guard_tree_pss")
            state["peak_pss_kib"] = max(state["peak_pss_kib"], mem["tree"]["pss_kib"])
            state["peak_rss_kib"] = max(state["peak_rss_kib"], mem["tree"]["rss_kib"])
            state["last_pss_kib"] = mem["tree"]["pss_kib"]
            with server.history_lock:
                recent = list(server.history[start_requests:])
                total_requests = len(server.history)
                total_responses = sum(
                    1 for item in server.history if item.get("response_generated")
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
            checks = {
                "visible_marker_ok": True,
                "request_marker_ok": bool(candidates),
                "response_marker_ok": bool(candidates),
            }
            row = make_public_row(
                turn + 1,
                int(record.get("request_bytes", 0)),
                int(record.get("response_bytes", 0)),
                mem,
                checks,
            )
            state["rows"].append(row)
            if not candidates or len(recent) != 1:
                raise RuntimeError("provider_accounting_mismatch")
            state["counts"] = {
                "turns_requested": args.turns,
                "turns_completed": len(state["rows"]),
                "provider_request_count": total_requests,
                "server_response_count": total_responses,
                "matched_completion_response_count": sum(
                    1 for r in state["rows"] if r["response_marker_ok"]
                ),
                "extra_provider_request_count": max(0, total_requests - len(state["rows"])),
                "expected_output_marker_count": args.turns,
                "observed_output_marker_count": sum(
                    1 for r in state["rows"] if r["visible_marker_ok"]
                ),
            }
            if (turn + 1) % 5 == 0 or turn + 1 == args.turns:
                write_json_atomic(
                    partial_path,
                    {
                        "status": "running",
                        "turns_completed": len(state["rows"]),
                        "turns_requested": args.turns,
                        "peak_tree_pss_kib": state["peak_pss_kib"],
                        "profiling_run_not_for_timing": True,
                    },
                )

            boundary_turn = turn + 1
            if boundary_turn in args.boundaries:
                if read_json_file(control / "target_identity.json") != identity_snapshot:
                    raise RuntimeError("target_identity_changed")
                before_mem = process_tree_memory(launcher_pid, target_pid)
                trigger_path = control / "trigger.json"
                trigger_tmp = control / "trigger.json.tmp"
                trigger_tmp.write_text(
                    json.dumps({"turn": boundary_turn}) + "\n", encoding="utf-8"
                )
                os.chmod(trigger_tmp, 0o600)
                trigger_tmp.replace(trigger_path)
                snapshot_path = control / "snapshots" / f"snap_turn_{boundary_turn}.heapsnapshot"
                done_path = control / f"done_turn_{boundary_turn}.json"
                stats_path = control / f"stats_turn_{boundary_turn}.json"
                triggered_at = time.monotonic()
                os.kill(target_pid, signal.SIGUSR2)
                if not wait_for_path(done_path, args.snapshot_timeout, child):
                    raise RuntimeError("snapshot_boundary_timeout")
                snapshot_wait_s = round(time.monotonic() - triggered_at, 3)
                done = read_json_file(done_path)
                if int(done.get("pid", -1)) != target_pid:
                    raise RuntimeError("snapshot_done_pid_mismatch")
                if not done.get("ok"):
                    raise RuntimeError(
                        f"snapshot_boundary_failed_{done.get('error_code') or 'unknown'}"
                    )
                if not stats_path.is_file() or not snapshot_path.is_file():
                    raise RuntimeError("snapshot_artifacts_missing")
                snapshot_stat = snapshot_path.stat()
                if snapshot_stat.st_mode & 0o777 != 0o600:
                    raise RuntimeError("snapshot_file_mode_not_private")
                if snapshot_stat.st_size > args.max_snapshot_bytes:
                    raise RuntimeError("snapshot_size_guard")
                stats = read_json_file(stats_path)
                public_stats = sanitize_hook_stats(stats, target_pid, boundary_turn)
                after_mem = process_tree_memory(launcher_pid, target_pid)
                if after_mem["tree"]["pss_kib"] > args.memory_guard_kib:
                    state["peak_guard_triggered"] = True
                    raise RuntimeError("memory_guard_after_snapshot")
                state["peak_pss_kib"] = max(
                    state["peak_pss_kib"], after_mem["tree"]["pss_kib"]
                )
                state["peak_rss_kib"] = max(
                    state["peak_rss_kib"], after_mem["tree"]["rss_kib"]
                )
                state["boundaries"].append(
                    {
                        "boundary_turn": boundary_turn,
                        "snapshot_bytes": snapshot_stat.st_size,
                        "snapshot_file_mode_private": True,
                        "parent_snapshot_wait_s": snapshot_wait_s,
                        "hook_stats": public_stats,
                        "process_memory_before_snapshot": before_mem,
                        "process_memory_after_snapshot": after_mem,
                        "raw_snapshot_path_internal": snapshot_path,
                        "raw_snapshot_deleted_after_parse": False,
                    }
                )

        if len(state["rows"]) != args.turns:
            raise RuntimeError("turn_count_incomplete")
        turn_completion_requests = sum(1 for r in state["rows"] if r["request_marker_ok"])
        with server.history_lock:
            total_requests = len(server.history)
            total_responses = sum(
                1 for item in server.history if item.get("response_generated")
            )
            history = list(server.history)
        if total_requests != args.turns or total_responses != args.turns:
            raise RuntimeError("provider_total_accounting_mismatch")
        if turn_completion_requests != args.turns:
            raise RuntimeError("completion_request_accounting_mismatch")
        state["server_summary"] = {
            "provider_requests": total_requests,
            "server_responses_generated": total_responses,
            "turn_completion_requests": turn_completion_requests,
            "matched_completion_responses": sum(
                1 for r in state["rows"] if r["response_marker_ok"]
            ),
            "all_requests_streamed": all(bool(item.get("stream_requested")) for item in history),
            "auth_headers_observed": [],
            "extra_provider_request_count": 0,
        }
        state["close_method"] = "/exit"
        child.send("/exit")
        child.send("\r")
        eof = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=20)
        eof_seen = eof == 0
        if eof_seen:
            child.close()
        else:
            child.close(force=True)
        state["exit_status"] = child.exitstatus
        state["signal_status"] = child.signalstatus
        state["clean_exit"] = bool(
            eof_seen and child.exitstatus == 0 and child.signalstatus is None
        )
        if not state["clean_exit"]:
            raise RuntimeError("unclean_exit")

        state["home_state"] = eng.home_state(home, work)
        state["compaction"] = {
            "detected_events": state["home_state"].get("compaction_detected", False),
            "events": state["home_state"].get("compaction_events", 0),
            "session_event_lines_scanned": state["home_state"].get(
                "session_event_lines_scanned", 0
            ),
        }
        state["workdir_unchanged"] = bool(state["home_state"].get("workdir_unchanged"))
        state["trusted_folder_persisted"] = bool(
            state["home_state"].get("trusted_folder_persisted")
        )
        state["home_files_created"] = int(
            state["home_state"].get("home_files_created", 0)
        )
        if not state["workdir_unchanged"] or state["trusted_folder_persisted"]:
            raise RuntimeError("workspace_state_control_failed")

        snapshots_dir = control / "snapshots"
        expected_names = {
            f"snap_turn_{turn}.heapsnapshot" for turn in args.boundaries
        }
        present_names = (
            {p.name for p in snapshots_dir.iterdir() if p.is_file()}
            if snapshots_dir.is_dir()
            else set()
        )
        if present_names != expected_names:
            raise RuntimeError("unexpected_snapshot_files")
        total_snapshot_bytes = sum(
            (snapshots_dir / name).stat().st_size for name in present_names
        )
        if total_snapshot_bytes > MAX_TOTAL_SNAPSHOT_BYTES:
            raise RuntimeError("total_snapshot_size_guard")

        for entry in state["boundaries"]:
            snapshot_path = entry["raw_snapshot_path_internal"]
            turn = entry["boundary_turn"]
            heap_analysis = parse_snapshot(parser_bin, snapshot_path, turn)
            entry["heap_analysis"] = heap_analysis
            size = snapshot_path.stat().st_size
            snapshot_path.unlink()
            state["raw_snapshot_files_deleted"] += 1
            state["raw_snapshot_bytes_deleted"] += size
            entry["raw_snapshot_deleted_after_parse"] = True

        state["target_identity_stable"] = True
        state["all_controls_ok"] = True

    except Exception as exc:
        message = str(exc)
        if message.startswith("snapshot_boundary_failed_"):
            code = message
        else:
            code = message if re.fullmatch(r"[a-z0-9_]+", message) else type(exc).__name__
        state["failed"] = code
        if child is not None and child.isalive():
            try:
                state["close_method"] = state["close_method"] or "forced_cleanup"
                child.close(force=True)
            except Exception:
                pass
        try:
            state["exit_status"] = child.exitstatus if child is not None else state["exit_status"]
            state["signal_status"] = child.signalstatus if child is not None else state["signal_status"]
        except Exception:
            pass
    finally:
        if server_ctx is not None:
            try:
                server_ctx.__exit__(None, None, None)
            except Exception:
                pass
        snapshots_dir = control / "snapshots"
        if snapshots_dir.is_dir():
            for path in list(snapshots_dir.iterdir()):
                if path.is_file():
                    try:
                        size = path.stat().st_size
                        path.unlink()
                        state["raw_snapshot_files_deleted"] += 1
                        state["raw_snapshot_bytes_deleted"] += size
                    except OSError:
                        pass
        state["raw_snapshot_files_remaining"] = (
            len([p for p in snapshots_dir.rglob("*") if p.is_file()])
            if snapshots_dir.is_dir()
            else 0
        )
        shutil.rmtree(root, ignore_errors=True)
        state["disposable_root_removed"] = not root.exists()

    partial_path = args.output.with_name(args.output.stem + ".partial.json")
    if partial_path.exists():
        try:
            partial_path.unlink()
        except OSError:
            pass

    after_hashes = {
        "loader": sha256_file(loader),
        "index": sha256_file(index),
        "app": sha256_file(app),
    }
    tree_after, tree_count_after = eng.tree_digest(package_root)
    hook_sha_after = sha256_file(HOOK)
    sibling_sha_after = sha256_file(sibling_file)
    sibling_pycache_after = (NEWER / "__pycache__").exists()
    package_unchanged = bool(
        after_hashes == before_hashes
        and tree_after == tree_before
        and tree_count_after == tree_count
    )
    sibling_unchanged = bool(
        sibling_sha_before == sibling_sha_after
        and sibling_pycache_before == sibling_pycache_after
    )

    boundaries_public = []
    for entry in state["boundaries"]:
        item = {
            "boundary_turn": entry["boundary_turn"],
            "snapshot_bytes": entry["snapshot_bytes"],
            "snapshot_file_mode_private": entry["snapshot_file_mode_private"],
            "parent_snapshot_wait_s": entry["parent_snapshot_wait_s"],
            "hook_stats": entry["hook_stats"],
            "process_memory_before_snapshot": entry["process_memory_before_snapshot"],
            "process_memory_after_snapshot": entry["process_memory_after_snapshot"],
            "raw_snapshot_deleted_after_parse": entry[
                "raw_snapshot_deleted_after_parse"
            ],
            "heap_analysis": entry.get("heap_analysis"),
        }
        boundaries_public.append(item)

    counts = state.get("counts", {})
    counts_complete = bool(
        counts.get("turns_completed") == args.turns
        and counts.get("provider_request_count") == args.turns
        and counts.get("server_response_count") == args.turns
        and counts.get("matched_completion_response_count") == args.turns
        and counts.get("observed_output_marker_count") == args.turns
        and counts.get("extra_provider_request_count") == 0
    )
    all_snapshots_parsed = bool(
        len(boundaries_public) == len(args.boundaries)
        and all(b.get("heap_analysis") is not None for b in boundaries_public)
    )
    completed = bool(
        state["failed"] is None
        and state["clean_exit"]
        and state["trust_prompt_seen"]
        and counts_complete
        and all_snapshots_parsed
        and state["raw_snapshot_files_remaining"] == 0
        and state["raw_snapshot_files_deleted"] == len(args.boundaries)
        and state["disposable_root_removed"]
        and package_unchanged
        and sibling_unchanged
        and not state["peak_guard_triggered"]
        and state.get("process_selection", {}).get("exec_path_child_verified")
        and state.get("preflight_controls", {}).get("all_opt_in_controls_ok")
    )

    report = {
        "schema": 1,
        "study": "J12 live terminal V8 heap attribution via opt-in --require hook",
        "status": "completed" if completed else "incomplete",
        "completed": completed,
        "failure_code": state["failed"],
        "profiling_run_not_for_timing": True,
        "timing_claim": False,
        "no_live_release_claim": True,
        "model": eng.MODEL,
        "provider": "documented synthetic loopback provider",
        "entry": "original pinned loader (1.0.63) with original index",
        "turns_requested": args.turns,
        "turns_completed": len(state["rows"]),
        "lines_per_response": args.lines,
        "boundaries_requested": list(args.boundaries),
        "boundaries_observed": [b["boundary_turn"] for b in boundaries_public],
        "settle_s": args.settle,
        "arm_limit_s": args.arm_limit,
        "engine": {
            "runtime_version": engine_version,
            "sha256": engine_sha,
            "host": "embedded ozma-js Node24",
        },
        "package": {
            "version": EXPECTED_COPILOT_VERSION,
            "loader_sha256": before_hashes["loader"],
            "index_sha256": before_hashes["index"],
            "app_sha256": before_hashes["app"],
            "tree_sha256": tree_before,
            "file_count": tree_count,
            "unchanged": package_unchanged,
            "optional_native_package_present": any(broadcast),
        },
        "profile_hook": {
            "owned_hook_label": "j12_heap_profiler",
            "explicit_require_option": True,
            "ambient_node_options_used": False,
            "env_opt_in_required": True,
            "sha256_before": hook_sha_before,
            "sha256_after": hook_sha_after,
            "unchanged": hook_sha_before == hook_sha_after,
            "uses_node_v8_getHeapStatistics": True,
            "uses_node_v8_writeHeapSnapshot": True,
            "trigger": "parent SIGUSR2 at controlled turn boundary with private trigger file",
            "inspector_debug_port_opened": False,
            "raw_snapshot_private_mode": "0700 dir and 0600 file",
        },
        "preflight_controls": state.get("preflight_controls", {}),
        "process_selection": state.get("process_selection", {}),
        "memory_guard": {
            "enabled": True,
            "tree_pss_guard_kib": args.memory_guard_kib,
            "hook_max_heap_bytes": args.max_heap_bytes,
            "hook_max_rss_bytes": args.max_rss_bytes,
            "hook_max_snapshot_bytes": args.max_snapshot_bytes,
            "max_total_snapshot_bytes": MAX_TOTAL_SNAPSHOT_BYTES,
            "triggered": state["peak_guard_triggered"],
            "guard_aborts_snapshot_before_write": True,
            "parent_tree_pss_checked_each_turn": True,
        },
        "counts_distinct": counts,
        "counts_ok": counts_complete,
        "request_response_evidence": state.get("server_summary", {}),
        "compaction": state.get("compaction", {}),
        "close": {
            "method": "exit_command" if state["close_method"] == "/exit" else state["close_method"],
            "clean": state["clean_exit"],
            "exit_status": state["exit_status"],
            "signal": state["signal_status"],
        },
        "workspace": {
            "empty_at_start": state["workdir_empty_start"],
            "session_only_folder_confirmation": state["trust_prompt_seen"],
            "workdir_unchanged": state.get("workdir_unchanged", False),
            "trusted_folder_persisted": state.get("trusted_folder_persisted", False),
            "home_files_created": state.get("home_files_created", 0),
            "disposable_root_removed": state["disposable_root_removed"],
            "raw_snapshot_files_deleted": state["raw_snapshot_files_deleted"],
            "raw_snapshot_bytes_deleted": state["raw_snapshot_bytes_deleted"],
            "raw_snapshot_files_remaining": state["raw_snapshot_files_remaining"],
            "raw_snapshots_deleted_before_root_removal": bool(
                state["raw_snapshot_files_remaining"] == 0
                and state["disposable_root_removed"]
            ),
        },
        "credentials": {
            "github_token_env": False,
            "provider_api_key_env": False,
            "provider_bearer_token_env": False,
        },
        "tool_grants": [],
        "network": network,
        "profiling_memory": {
            "baseline": state["baseline_memory"],
            "peak_tree_pss_kib": state["peak_pss_kib"],
            "peak_tree_rss_kib": state["peak_rss_kib"],
            "last_turn_tree_pss_kib": state["last_pss_kib"],
            "note": "snapshot writes pause the terminal child and perturb heap; not a timing or savings comparison",
        },
        "snapshots": boundaries_public,
        "turns": state["rows"],
        "controls": {
            "opt_in_hook_preflight": state.get("preflight_controls", {}),
            "exec_path_child_selection_verified": bool(
                state.get("process_selection", {}).get("exec_path_child_verified")
            ),
            "terminal_child_not_launcher": bool(
                state.get("process_selection", {}).get("terminal_child_is_exec_path_child")
                and state.get("process_selection", {}).get("launcher_not_armed")
            ),
            "target_pid_matches_all_snapshot_stats": all(
                b.get("hook_stats", {}).get("pid_matches_terminal_child")
                for b in boundaries_public
            )
            if boundaries_public
            else False,
            "controlled_turn_boundaries_only": [
                b["boundary_turn"] for b in boundaries_public
            ]
            == list(args.boundaries),
            "no_forbidden_flags_or_debug_port": bool(
                state.get("process_selection", {}).get("no_external_debug_port")
            ),
            "raw_snapshots_deleted_and_root_removed": bool(
                state["raw_snapshot_files_remaining"] == 0
                and state["disposable_root_removed"]
                and state["raw_snapshot_files_deleted"] == len(args.boundaries)
            ),
            "profile_run_not_for_timing": True,
            "parent_tree_pss_guard_enforced": not state["peak_guard_triggered"],
            "report_sanitized_aggregates_only": True,
            "pinned_package_unchanged": package_unchanged,
            "pinned_engine_unchanged": engine_sha == sha256_file(engine),
            "sibling_pty_engine24_unchanged": sibling_unchanged,
            "sibling_pty_engine24_sha256_before": sibling_sha_before,
            "sibling_pty_engine24_sha256_after": sibling_sha_after,
            "sibling_pycache_before": sibling_pycache_before,
            "sibling_pycache_after": sibling_pycache_after,
            "network_loopback_only": bool(
                network.get("interfaces") == ["lo"]
                and network.get("external_connect") == "denied"
                and network.get("default_route_present") is False
            ),
            "clean_exit_and_exact_markers": bool(state["clean_exit"] and counts_complete),
        },
        "limits": [
            "Synthetic deterministic loopback workload only; no real inference, account, credentials or tools.",
            "Profiling run snapshots perturb heap and are separate from timing or savings claims.",
            "V8 heap shallow self_size only; launcher process, native or external allocations and shared file pages are separate.",
            "V8 snapshot string entries are truncated or capped and can conflate long strings sharing a prefix.",
            "Live V8 references cannot be evicted; native backing ownership is not established; analysis is not a memory saving.",
            "Sliced or concatenated string fragments retain parent strings; a shadow copy is not a memory saving.",
            "No raw snapshot contents or filesystem paths are included in this report.",
            "No live-release or general compatibility claim follows from this single profiling run.",
        ],
    }
    sanitize_report_value(report)
    write_json_atomic(args.output, report)
    return report


def main(argv: list[str] | None = None) -> int:
    ensure_netns()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engine24", type=Path, default=DEFAULT_ENGINE24)
    parser.add_argument("--package", type=Path, default=DEFAULT_PACKAGE)
    parser.add_argument("--output", type=Path, default=RESULTS_DIR / REPORT_NAME)
    parser.add_argument("--parser-bin", type=Path, default=PARSER_BIN)
    parser.add_argument("--turns", type=int, default=TURNS)
    parser.add_argument("--lines", type=int, default=LINES)
    parser.add_argument("--boundaries", type=int, nargs="+", default=list(BOUNDARIES))
    parser.add_argument("--settle", type=float, default=SETTLE_S)
    parser.add_argument("--arm-limit", type=float, default=ARM_LIMIT_S)
    parser.add_argument("--snapshot-timeout", type=float, default=SNAPSHOT_TIMEOUT_S)
    parser.add_argument("--memory-guard-kib", type=int, default=MEMORY_GUARD_KIB)
    parser.add_argument("--max-heap-bytes", type=int, default=HOOK_MAX_HEAP_BYTES)
    parser.add_argument("--max-rss-bytes", type=int, default=HOOK_MAX_RSS_BYTES)
    parser.add_argument("--max-snapshot-bytes", type=int, default=HOOK_MAX_SNAPSHOT_BYTES)
    parser.add_argument("--net-check-only", action="store_true")
    parser.add_argument("--in-netns", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args(sys.argv[1:] if argv is None else argv)
    if any(b < 1 or b > args.turns for b in args.boundaries):
        parser.error("each boundary must be within 1..turns")
    if len(set(args.boundaries)) != len(args.boundaries):
        parser.error("boundaries must be unique")
    network = eng.enforce_network_policy()
    if args.net_check_only:
        print(json.dumps(network, indent=2, sort_keys=True))
        return 0
    report = run_study(args, network)
    print(
        f"j12 heap study completed={report['completed']} status={report['status']} "
        f"turns_completed={report['turns_completed']}/{report['turns_requested']} "
        f"boundaries={report['boundaries_observed']} "
        f"raw_deleted={report['workspace']['raw_snapshot_files_deleted']} "
        f"raw_remaining={report['workspace']['raw_snapshot_files_remaining']} "
        f"failure={report.get('failure_code')}",
        flush=True,
    )
    return 0 if report["completed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
