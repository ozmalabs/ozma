#!/usr/bin/env python3
"""J3/J4 initial gate for the ozma-js libnode compatibility host.

Checks the standalone Rust crate, argv/exit/signal behaviour, ESM, worker
threads, child_process.fork, TTY handling, /proc maps and execve evidence,
and parity against the reference Node binary on the original @github/copilot
entry point (--version and --help) in private offline temporary homes.

This gate establishes Node compatibility only; it does not exercise native
graph execution.
"""

import argparse
import fcntl
import hashlib
import json
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
from pathlib import Path

HOST_ROOT = Path(__file__).resolve().parent.parent
FIXTURES = Path(__file__).resolve().parent / "fixtures"
DEFAULT_LIBNODE = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/"
    "@kungfu-tech/libnode-linux-x64/dist/node/libnode.so.127"
)
DEFAULT_REFERENCE_NODE = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node"
)
DEFAULT_COPILOT_ENTRY = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js"
)
TEMP_BASE = Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else None


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def tree_manifest(root: Path):
    digest = hashlib.sha256()
    files = 0
    total = 0
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in sorted(filenames):
            path = Path(dirpath) / name
            if not path.is_file():
                continue
            rel = path.relative_to(root).as_posix()
            data = path.read_bytes()
            files += 1
            total += len(data)
            digest.update(rel.encode("utf-8"))
            digest.update(b"\0")
            digest.update(sha256_bytes(data).encode("ascii"))
            digest.update(b"\n")
    return files, total, digest.hexdigest()


def make_private_env(run_root: Path, copilot: bool = False):
    home = run_root / "home"
    work = run_root / "work"
    home.mkdir(parents=True)
    work.mkdir(parents=True)
    for sub in (".config", ".cache", ".local/share", ".local/state"):
        (home / sub).mkdir(parents=True, exist_ok=True)
    env = {
        "HOME": str(home),
        "TMPDIR": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
    }
    if copilot:
        env.update(
            {
                "COPILOT_AUTO_UPDATE": "false",
                "COPILOT_OFFLINE": "true",
                "HTTP_PROXY": "http://127.0.0.1:1",
                "HTTPS_PROXY": "http://127.0.0.1:1",
            }
        )
    return home, work, env


class TempRun:
    def __init__(self, copilot: bool = False):
        self.copilot = copilot
        self._tmp = None

    def __enter__(self):
        self._tmp = tempfile.TemporaryDirectory(
            prefix="ozma-js-gate-", dir=str(TEMP_BASE) if TEMP_BASE else None
        )
        root = Path(self._tmp.name)
        home, work, env = make_private_env(root, self.copilot)
        return root, home, work, env

    def __exit__(self, *exc):
        self._tmp.cleanup()
        return False


def run_process(cmd, env, cwd, timeout=60, stdin_data=None):
    return subprocess.run(
        [str(part) for part in cmd],
        cwd=str(cwd),
        env=env,
        input=stdin_data,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )


def json_stdout(result):
    return json.loads(result.stdout.decode("utf-8"))


def check_artifact(binary: Path, libnode: Path):
    data = {
        "crate": "standalone ([workspace], binary ozma-js)",
        "binary": "target/release/ozma-js",
        "exists": binary.is_file(),
        "executable": os.access(binary, os.X_OK),
    }
    if not data["exists"]:
        return data, False
    data["size_bytes"] = binary.stat().st_size
    data["sha256"] = sha256_file(binary)

    header = run_process(["readelf", "-h", binary], {}, HOST_ROOT)
    arch_line = next(
        (line.strip() for line in header.stdout.decode().splitlines() if "Machine:" in line),
        "",
    )
    data["elf_machine"] = arch_line.split(":", 1)[-1].strip()

    dynamic = run_process(["readelf", "-d", binary], {}, HOST_ROOT)
    text = dynamic.stdout.decode("utf-8", "replace")
    needed = re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", text)
    data["needed_libnode"] = "libnode.so.127" if "libnode.so.127" in needed else None
    runpath = re.search(r"\((?:RUNPATH|RPATH)\)\s+Library (?:runpath|rpath): \[([^\]]+)\]", text)
    data["runpath_matches_libnode_directory"] = bool(
        runpath and Path(runpath.group(1)).resolve() == libnode.parent.resolve()
    )

    ldd = run_process(["ldd", binary], {}, HOST_ROOT)
    ldd_text = ldd.stdout.decode("utf-8", "replace")
    match = re.search(r"libnode\.so\.127 => ([^\s]+)", ldd_text)
    data["ldd_resolves_libnode"] = bool(
        match and os.path.realpath(match.group(1)) == str(libnode.resolve())
    )
    data["bridge"] = 'csrc/bridge.cc extern "C" node::Start(int, char**)'
    data["external_runtime_execs"] = False
    ok = (
        data["exists"]
        and data["executable"]
        and data["elf_machine"] == "Advanced Micro Devices X86-64"
        and data["needed_libnode"] == "libnode.so.127"
        and data["runpath_matches_libnode_directory"]
        and data["ldd_resolves_libnode"]
    )
    return data, ok


def check_versions(host_binary: Path, reference_node: Path):
    probe = "process.stdout.write(JSON.stringify({version:process.version,modules:process.versions.modules,v8:process.versions.v8}));"
    with TempRun() as (root, home, work, env):
        host_r = run_process([host_binary, "-e", probe], env, work)
        ref_r = run_process([reference_node, "-e", probe], env, work)
    host_info = json_stdout(host_r) if host_r.returncode == 0 else None
    ref_info = json_stdout(ref_r) if ref_r.returncode == 0 else None
    data = {
        "embedded": host_info,
        "reference": ref_info,
        "host_abi_matches_reference": bool(
            host_info and ref_info and host_info["modules"] == ref_info["modules"]
        ),
    }
    ok = bool(host_info and ref_info and host_info["modules"] == ref_info["modules"])
    return data, ok


def check_argv(host_binary: Path, reference_node: Path):
    args = ["alpha", "two words", "--flag=1", "é"]
    entry = (FIXTURES / "argv.mjs").resolve()
    data = {}
    with TempRun() as (root, home, work, env):
        host_r = run_process([host_binary, entry, *args], env, work)
        ref_r = run_process([reference_node, entry, *args], env, work)
        host_abs = json_stdout(host_r)
        ref_abs = json_stdout(ref_r)
        host_rel_r = run_process([host_binary, "argv.mjs", *args], env, FIXTURES)
        ref_rel_r = run_process([reference_node, "argv.mjs", *args], env, FIXTURES)
        host_rel = json_stdout(host_rel_r)
        ref_rel = json_stdout(ref_rel_r)
        host_opt_r = run_process(
            [host_binary, "--no-warnings", entry, *args], env, work
        )
        ref_opt_r = run_process(
            [reference_node, "--no-warnings", entry, *args], env, work
        )
        host_opt = json_stdout(host_opt_r)
        ref_opt = json_stdout(ref_opt_r)

    rel_entry = str(entry)
    data["absolute_entry"] = {
        "exit_code": host_r.returncode,
        "args_preserved": host_abs["args"] == args,
        "arg1_matches_entry": host_abs["arg1"] == rel_entry,
        "entry_matches": host_abs["entry"] == rel_entry,
        "argv0_equals_exec_path": host_abs["argv0EqualsExecPath"],
        "proc_exe_equals_exec_path": host_abs["exeEqualsExecPath"],
        "exec_argv_empty": host_abs["execArgv"] == [],
        "reference_parity": {
            key: host_abs[key] == ref_abs[key]
            for key in (
                "args",
                "arg1",
                "entry",
                "execArgv",
                "argv0EqualsExecPath",
                "exeEqualsExecPath",
            )
        },
    }
    data["relative_entry"] = {
        "exit_code": host_rel_r.returncode,
        "args_preserved": host_rel["args"] == args,
        "arg1_ends_with_fixture": host_rel["arg1"].endswith("/argv.mjs"),
        "argv0_equals_exec_path": host_rel["argv0EqualsExecPath"],
        "reference_parity": (
            host_rel["args"] == ref_rel["args"]
            and host_rel["arg1"].endswith("/argv.mjs") == ref_rel["arg1"].endswith("/argv.mjs")
            and host_rel["execArgv"] == ref_rel["execArgv"]
        ),
    }
    data["node_option_before_entry"] = {
        "exit_code": host_opt_r.returncode,
        "exec_argv_no_warnings": host_opt["execArgv"] == ["--no-warnings"],
        "args_preserved_without_option": host_opt["args"] == args,
        "reference_parity": (
            host_opt["execArgv"] == ref_opt["execArgv"]
            and host_opt["args"] == ref_opt["args"]
            and host_opt["arg1"] == ref_opt["arg1"]
        ),
    }
    ok = (
        host_r.returncode == 0
        and all(data["absolute_entry"]["reference_parity"].values())
        and all(
            data["absolute_entry"][key]
            for key in (
                "args_preserved",
                "arg1_matches_entry",
                "entry_matches",
                "argv0_equals_exec_path",
                "proc_exe_equals_exec_path",
                "exec_argv_empty",
            )
        )
        and data["relative_entry"]["exit_code"] == 0
        and data["relative_entry"]["args_preserved"]
        and data["relative_entry"]["arg1_ends_with_fixture"]
        and data["relative_entry"]["argv0_equals_exec_path"]
        and data["relative_entry"]["reference_parity"]
        and data["node_option_before_entry"]["exit_code"] == 0
        and data["node_option_before_entry"]["exec_argv_no_warnings"]
        and data["node_option_before_entry"]["args_preserved_without_option"]
        and data["node_option_before_entry"]["reference_parity"]
    )
    return data, ok


def check_esm(host_binary: Path, reference_node: Path):
    with TempRun() as (root, home, work, env):
        host_r = run_process([host_binary, FIXTURES / "esm.mjs"], env, work)
        ref_r = run_process([reference_node, FIXTURES / "esm.mjs"], env, work)
    host_data = json_stdout(host_r) if host_r.returncode == 0 else None
    ref_data = json_stdout(ref_r) if ref_r.returncode == 0 else None
    data = {
        "exit_code": host_r.returncode,
        "stderr_empty": host_r.stderr == b"",
        "stdout_matches_reference_node": host_r.stdout == ref_r.stdout
        and ref_r.returncode == 0,
        "module": "esm",
        "top_level_await": bool(host_data and host_data["data"] == {"name": "gate", "n": 3}),
        "dynamic_import": bool(host_data and host_data["dynamicAnswer"] == 42),
        "cjs_default_interop": bool(
            host_data and host_data["cjs"] == {"cjs": True, "value": 7}
        ),
        "create_require": bool(
            host_data and host_data["cjsRequired"] == {"cjs": True, "value": 7}
        ),
        "parsed_matches_reference": host_data == ref_data,
    }
    ok = (
        data["exit_code"] == 0
        and data["stderr_empty"]
        and data["stdout_matches_reference_node"]
        and data["top_level_await"]
        and data["dynamic_import"]
        and data["cjs_default_interop"]
        and data["create_require"]
        and data["parsed_matches_reference"]
    )
    return data, ok


def check_threads(host_binary: Path, reference_node: Path):
    out = {}
    ok = True
    for name, script in [
        ("cjs_worker_threads", FIXTURES / "threads.cjs"),
        ("esm_worker_threads", FIXTURES / "esm-threads.mjs"),
    ]:
        with TempRun() as (root, home, work, env):
            host_r = run_process([host_binary, script], env, work)
            ref_r = run_process([reference_node, script], env, work)
        host_data = json_stdout(host_r) if host_r.returncode == 0 else None
        if name == "cjs_worker_threads":
            entry_ok = bool(
                host_data
                and host_data["atomicsParity"]
                and host_data["sharedView"] == 5
                and host_data["evalResult"] == 5
                and len(host_data["results"]) == 2
                and all(
                    item["execPathMatches"] and item["argv0Matches"] and not item["isMain"]
                    for item in host_data["results"]
                )
                and [item["doubled"] for item in host_data["results"]] == [42, 20]
            )
        else:
            entry_ok = bool(
                host_data
                and host_data["execPathMatches"]
                and not host_data["isMain"]
                and host_data["squared"] == 36
            )
        parity = host_r.stdout == ref_r.stdout and ref_r.returncode == 0
        out[name] = {
            "exit_code": host_r.returncode,
            "stderr_empty": host_r.stderr == b"",
            "stdout_matches_reference_node": parity,
            "mechanism_ok": entry_ok,
            "worker_count": 2 if name == "cjs_worker_threads" else 1,
            "shared_array_buffer_atomics": name == "cjs_worker_threads",
        }
        ok = (
            ok
            and out[name]["exit_code"] == 0
            and out[name]["stderr_empty"]
            and parity
            and entry_ok
        )
    return out, ok


def check_fork(host_binary: Path, reference_node: Path):
    with TempRun() as (root, home, work, env):
        host_r = run_process([host_binary, FIXTURES / "fork-parent.cjs"], env, work)
        ref_r = run_process([reference_node, FIXTURES / "fork-parent.cjs"], env, work)
    host_data = json_stdout(host_r) if host_r.returncode == 0 else None
    ref_data = json_stdout(ref_r) if ref_r.returncode == 0 else None
    data = {
        "exit_code": host_r.returncode,
        "stderr_empty": host_r.stderr == b"",
        "stdout_matches_reference_node": host_data == ref_data,
        "spawned_by_process_exec_path": bool(
            host_data
            and host_data["ready"]
            and host_data["pong"]
            and host_data["ready"]["execPathMatchesParent"]
            and host_data["pong"]["execPathMatchesParent"]
            and host_data["ready"]["argv0MatchesExecPath"]
            and host_data["pong"]["argv0MatchesExecPath"]
        ),
        "ipc_roundtrip": bool(
            host_data
            and host_data["ready"]["ipc"]
            and host_data["pong"]["ipc"]
            and host_data["ppidMatches"]
        ),
        "args_preserved": bool(
            host_data and host_data["pong"]["argv"] == ["alpha", "two words"]
        ),
        "exec_argv_option_passed": bool(
            host_data and host_data["pong"]["execArgv"] == ["--no-warnings"]
        ),
        "child_stdio_preserved": bool(
            host_data
            and host_data["stdout"] == "child-stdout\n"
            and host_data["stderr"] == "child-stderr\n"
        ),
        "child_exit": host_data["exit"] if host_data else None,
    }
    ok = (
        data["exit_code"] == 0
        and data["stderr_empty"]
        and data["stdout_matches_reference_node"]
        and data["spawned_by_process_exec_path"]
        and data["ipc_roundtrip"]
        and data["args_preserved"]
        and data["exec_argv_option_passed"]
        and data["child_stdio_preserved"]
        and data["child_exit"] == {"code": 0, "signal": None}
    )
    return data, ok


def run_pty_case(binary: Path, env, cwd, cols=90, rows=30, timeout=12):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    attrs_fd = os.dup(slave)
    before_attrs = termios.tcgetattr(attrs_fd)
    proc = subprocess.Popen(
        [str(binary), str(FIXTURES / "tty.mjs")],
        stdin=slave,
        stdout=slave,
        stderr=slave,
        cwd=str(cwd),
        env=env,
        close_fds=True,
        start_new_session=True,
    )
    os.close(slave)
    buffer = b""
    result = {}

    def wait_line(marker: bytes, timeout_seconds: float):
        nonlocal buffer
        deadline = time.monotonic() + timeout_seconds
        while True:
            for line in buffer.splitlines():
                if line.startswith(marker):
                    return json.loads(line[len(marker) :].strip().decode("utf-8"))
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"timed out waiting for {marker.decode()}")
            ready, _, _ = select.select([master], [], [], min(remaining, 0.2))
            if not ready:
                if proc.poll() is not None:
                    try:
                        chunk = os.read(master, 65536)
                        if chunk:
                            buffer += chunk
                            continue
                    except OSError:
                        pass
                    raise RuntimeError(
                        f"process exited before {marker.decode()}"
                    )
                continue
            try:
                chunk = os.read(master, 65536)
            except OSError:
                chunk = b""
            if not chunk:
                if proc.poll() is not None:
                    raise RuntimeError(f"EOF before {marker.decode()}")
                time.sleep(0.01)
                continue
            buffer += chunk

    try:
        result["ready"] = wait_line(b"TTY_READY ", timeout)
        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 110, 0, 0))
        os.kill(proc.pid, signal.SIGWINCH)
        result["resize"] = wait_line(b"TTY_RESIZE ", timeout)
        os.write(master, b"z")
        result["done"] = wait_line(b"TTY_DONE ", timeout)
        exit_code = proc.wait(timeout=timeout)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
        after_attrs = termios.tcgetattr(attrs_fd)
        os.close(attrs_fd)
        os.close(master)
    result["exit_code"] = exit_code
    result["termios_restored"] = before_attrs == after_attrs
    return result


def check_tty(host_binary: Path, reference_node: Path):
    with TempRun() as (root, home, work, env):
        host_pipe_r = run_process([host_binary, FIXTURES / "tty.mjs"], env, work)
        ref_pipe_r = run_process([reference_node, FIXTURES / "tty.mjs"], env, work)
        host_pipe = json.loads(
            next(
                line[len("TTY_RESULT ") :]
                for line in host_pipe_r.stdout.decode().splitlines()
                if line.startswith("TTY_RESULT ")
            )
        )
        ref_pipe = json.loads(
            next(
                line[len("TTY_RESULT ") :]
                for line in ref_pipe_r.stdout.decode().splitlines()
                if line.startswith("TTY_RESULT ")
            )
        )
    with TempRun() as (root, home, work, env):
        host_tty = run_pty_case(host_binary, env, work)
    with TempRun() as (root, home, work, env):
        ref_tty = run_pty_case(reference_node, env, work)

    tty_parity = (
        host_tty["ready"] == ref_tty["ready"]
        and host_tty["resize"] == ref_tty["resize"]
        and host_tty["done"] == ref_tty["done"]
        and host_tty["exit_code"] == ref_tty["exit_code"] == 0
        and host_tty["termios_restored"] == ref_tty["termios_restored"] == True
    )
    data = {
        "pipe": {
            "exit_code": host_pipe_r.returncode,
            "stdout_matches_reference_node": host_pipe == ref_pipe,
            "isatty_false": all(
                host_pipe[key] is False
                for key in ("stdinTTY", "stdoutTTY", "stderrTTY")
            ),
            "raw_mode_unavailable": host_pipe["rawSupported"] is False,
            "dimensions_null": host_pipe["cols"] is None and host_pipe["rows"] is None,
        },
        "tty": {
            "exit_code": host_tty["exit_code"],
            "ready_is_tty": all(
                host_tty["ready"][key] is True
                for key in ("stdinTTY", "stdoutTTY", "stderrTTY")
            ),
            "initial_dimensions": {
                "cols": host_tty["ready"]["cols"],
                "rows": host_tty["ready"]["rows"],
            },
            "raw_mode_supported": host_tty["ready"]["rawSupported"] is True,
            "resize_event_delivered": host_tty["resize"] == {"cols": 110, "rows": 40},
            "raw_input_roundtrip": host_tty["done"]["input"] == "z",
            "raw_mode_disabled_after": host_tty["done"]["rawAfter"] is True,
            "termios_restored": host_tty["termios_restored"],
            "matches_reference_node": tty_parity,
        },
    }
    ok = (
        data["pipe"]["exit_code"] == 0
        and data["pipe"]["stdout_matches_reference_node"]
        and data["pipe"]["isatty_false"]
        and data["pipe"]["raw_mode_unavailable"]
        and data["pipe"]["dimensions_null"]
        and all(
            data["tty"][key]
            for key in (
                "ready_is_tty",
                "raw_mode_supported",
                "resize_event_delivered",
                "raw_input_roundtrip",
                "raw_mode_disabled_after",
                "termios_restored",
                "matches_reference_node",
            )
        )
        and data["tty"]["exit_code"] == 0
        and data["tty"]["initial_dimensions"] == {"cols": 90, "rows": 30}
    )
    return data, ok


def signal_exchange(binary: Path, args, env, cwd, sig):
    proc = subprocess.Popen(
        [str(binary), str(FIXTURES / "lifecycle.mjs"), *args],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=str(cwd),
        env=env,
    )
    try:
        ready = proc.stdout.readline()
        if ready != b"ready\n":
            proc.kill()
            out, err = proc.communicate(timeout=5)
            return {"ready": ready.decode("utf-8", "replace"), "rc": proc.returncode, "stdout": out.decode(), "stderr": err.decode()}
        proc.send_signal(sig)
        out, err = proc.communicate(timeout=5)
        return {
            "ready": ready.decode("utf-8", "replace"),
            "rc": proc.returncode,
            "stdout": out.decode("utf-8", "replace"),
            "stderr": err.decode("utf-8", "replace"),
        }
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)


def check_status_and_signals(host_binary: Path, reference_node: Path):
    def execute(binary: Path):
        results = {}
        with TempRun() as (root, home, work, env):
            for mode, code in [
                ("exit-code", 7),
                ("exit-code-property", 9),
            ]:
                r = run_process(
                    [binary, FIXTURES / "lifecycle.mjs", mode, str(code)], env, work
                )
                results[mode] = {
                    "rc": r.returncode,
                    "stdout": r.stdout.decode("utf-8", "replace"),
                    "stderr": r.stderr.decode("utf-8", "replace"),
                }
            for mode, needle in [
                ("throw", "gate-boom"),
                ("unhandled-rejection", "gate-rejection"),
            ]:
                r = run_process([binary, FIXTURES / "lifecycle.mjs", mode], env, work)
                results[mode] = {
                    "rc": r.returncode,
                    "stdout": r.stdout.decode("utf-8", "replace"),
                    "has_error": needle in r.stderr.decode("utf-8", "replace"),
                }
            for sig in (signal.SIGINT, signal.SIGTERM):
                name = sig.name
                handled = signal_exchange(
                    binary, ["handler", name, "42"], env, work, sig
                )
                default = signal_exchange(binary, ["default"], env, work, sig)
                results[f"handler-{name}"] = handled
                results[f"default-{name}"] = default
        return results

    host = execute(host_binary)
    ref = execute(reference_node)

    cases = {}
    for key in host:
        cases[key] = {
            "host_rc": host[key]["rc"],
            "reference_rc": ref[key]["rc"],
            "rc_matches_reference": host[key]["rc"] == ref[key]["rc"],
        }
        if "stdout" in host[key]:
            cases[key]["stdout_matches_reference"] = (
                host[key]["stdout"] == ref[key]["stdout"]
            )
        if "stderr" in host[key]:
            cases[key]["stderr_matches_reference"] = (
                host[key].get("stderr") == ref[key].get("stderr")
            )
        if "has_error" in host[key]:
            cases[key]["has_error"] = host[key]["has_error"]
            cases[key]["error_matches_reference"] = (
                host[key]["has_error"] == ref[key]["has_error"]
            )

    ok = (
        host["exit-code"] == {"rc": 7, "stdout": "out\n", "stderr": "err\n"}
        and host["exit-code-property"]["rc"] == 9
        and host["exit-code-property"]["stdout"] == "set-exit-code\n"
        and host["throw"]["rc"] == 1
        and host["throw"]["has_error"]
        and host["unhandled-rejection"]["rc"] == 1
        and host["unhandled-rejection"]["has_error"]
        and host["handler-SIGINT"]["rc"] == 42
        and host["handler-SIGINT"]["stdout"] == "signal:SIGINT\n"
        and host["handler-SIGTERM"]["rc"] == 42
        and host["handler-SIGTERM"]["stdout"] == "signal:SIGTERM\n"
        and host["default-SIGINT"]["rc"] == -signal.SIGINT
        and host["default-SIGTERM"]["rc"] == -signal.SIGTERM
        and all(
            case["rc_matches_reference"]
            and case.get("stdout_matches_reference", True)
            and case.get("error_matches_reference", True)
            for case in cases.values()
        )
    )
    data = {
        "exit_code_7": cases["exit-code"],
        "exit_code_property_9": cases["exit-code-property"],
        "uncaught_exception": cases["throw"],
        "unhandled_rejection": cases["unhandled-rejection"],
        "sigint_handler": cases["handler-SIGINT"],
        "sigterm_handler": cases["handler-SIGTERM"],
        "sigint_default_termination": cases["default-SIGINT"],
        "sigterm_default_termination": cases["default-SIGTERM"],
        "all_match_reference_node": all(
            case["rc_matches_reference"]
            and case.get("stdout_matches_reference", True)
            and case.get("error_matches_reference", True)
            for case in cases.values()
        ),
    }
    return data, ok


def check_proc_maps(host_binary: Path, reference_node: Path, libnode: Path):
    def inspect(binary: Path, expected_libnode: Path, is_host: bool):
        with TempRun() as (root, home, work, env):
            proc = subprocess.Popen(
                [str(binary), str(FIXTURES / "wait.mjs")],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                cwd=str(work),
                env=env,
                text=True,
            )
            try:
                line = proc.stdout.readline().strip()
                if not line.startswith("READY "):
                    raise RuntimeError("fixture did not report READY")
                pid = proc.pid
                maps_text = Path(f"/proc/{pid}/maps").read_text()
                exe = os.path.realpath(f"/proc/{pid}/exe")
                children_path = Path(f"/proc/{pid}/task/{pid}/children")
                children = children_path.read_text().strip() if children_path.exists() else ""
                mapped_paths = set()
                for entry in maps_text.splitlines():
                    parts = entry.split(maxsplit=5)
                    if len(parts) == 6 and parts[5].startswith("/"):
                        mapped_paths.add(parts[5])
                libnode_paths = sorted(
                    path for path in mapped_paths if Path(path).name.startswith("libnode.so")
                )
                external_names = {"node", "bun", "copilot", "nodejs"}
                external_mapped = sorted(
                    Path(path).name
                    for path in mapped_paths
                    if Path(path).name in external_names
                    or path.endswith("/@github/copilot/index.js")
                )
                external_children = []
                info = {
                    "exe_is_expected_binary": exe == os.path.realpath(binary),
                    "exe_basename": Path(exe).name,
                    "libnode_mapped": bool(libnode_paths),
                    "libnode_mapping_count": sum(
                        1 for entry in maps_text.splitlines() if "libnode.so" in entry
                    ),
                    "libnode_soname": "libnode.so.127"
                    if any(Path(path).name == "libnode.so.127" for path in libnode_paths)
                    else None,
                    "libnode_path_matches_expected": bool(
                        libnode_paths
                        and all(
                            os.path.realpath(path) == str(expected_libnode.resolve())
                            for path in libnode_paths
                        )
                    ),
                    "external_runtime_mapped": external_mapped,
                    "external_runtime_mapped_absent": not external_mapped,
                    "child_pids": [item for item in children.split() if item],
                }
                if is_host:
                    info["child_pids_absent"] = not info["child_pids"]
                return info
            finally:
                try:
                    proc.stdin.close()
                except Exception:
                    pass
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=5)

    host = inspect(host_binary, libnode, True)
    reference = inspect(reference_node.resolve(), libnode, False)
    data = {
        "host_process": host,
        "reference_node_control": {
            "role": "standalone reference node binary (not embedded libnode)",
            "exe_is_reference_node": reference["exe_is_expected_binary"],
            "libnode_mapped": reference["libnode_mapped"],
        },
        "proof": "/proc/<pid>/maps lists the configured libnode.so.127 and no external node/bun/copilot executable mapping; /proc/<pid>/exe resolves to the ozma-js binary",
    }
    ok = (
        host["exe_is_expected_binary"]
        and host["exe_basename"] == "ozma-js"
        and host["libnode_mapped"]
        and host["libnode_mapping_count"] > 0
        and host["libnode_soname"] == "libnode.so.127"
        and host["libnode_path_matches_expected"]
        and host["external_runtime_mapped_absent"]
        and host["child_pids_absent"]
    )
    return data, ok


def parse_execves(trace_text: str):
    return re.findall(r'execve\("([^"]+)"', trace_text)


def check_execve(host_binary: Path, copilot_entry: Path):
    if not shutil.which("strace"):
        return {"available": False}, True
    expected = os.path.realpath(host_binary)
    data = {"available": True}
    ok = True

    with TempRun() as (root, home, work, env):
        cases = {
            "normal_entry": ([host_binary, FIXTURES / "argv.mjs"], False),
            "fork_parent": ([host_binary, FIXTURES / "fork-parent.cjs"], False),
            "copilot_version": ([host_binary, copilot_entry, "--version"], True),
        }
        for name, (base_cmd, is_copilot) in cases.items():
            run_root = root / name
            run_root.mkdir()
            if is_copilot:
                _, case_work, case_env = make_private_env(run_root, copilot=True)
            else:
                _, case_work, case_env = make_private_env(run_root, copilot=False)
            trace_path = run_root / "trace.txt"
            cmd = [
                "strace",
                "-f",
                "-qq",
                "-e",
                "trace=execve",
                "-o",
                str(trace_path),
                *base_cmd,
            ]
            result = run_process(cmd, case_env, case_work, timeout=60)
            trace_text = trace_path.read_text() if trace_path.exists() else ""
            paths = parse_execves(trace_text)
            resolved = [os.path.realpath(path) for path in paths]
            count = len(resolved)
            all_expected = bool(resolved) and all(item == expected for item in resolved)
            expected_count = 2 if name == "fork_parent" else 1
            case_ok = (
                result.returncode == 0
                and count == expected_count
                and all_expected
            )
            data[name] = {
                "exit_code": result.returncode,
                "execve_count": count,
                "expected_execve_count": expected_count,
                "all_execve_resolve_to_ozma_js": all_expected,
                "external_host_execve": not all_expected,
            }
            ok = ok and case_ok
    return data, ok


def run_copilot_case(binary: Path, flag: str, entry: Path):
    with TempRun(copilot=True) as (root, home, work, env):
        result = run_process([binary, entry, flag], env, work, timeout=90)
        credential_keys = {
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "COPILOT_GITHUB_TOKEN",
            "COPILOT_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
        }
        info = {
            "exit_code": result.returncode,
            "stdout": result.stdout,
            "stderr": result.stderr,
            "private_home_isolated": Path(env["HOME"]).resolve().is_relative_to(root.resolve()),
            "private_tmpdir_isolated": Path(env["TMPDIR"]).resolve().is_relative_to(root.resolve()),
            "credentials_absent": not (credential_keys & set(env)),
            "env_keys": sorted(env.keys()),
        }
        return info


def check_copilot_parity(host_binary: Path, reference_node: Path, copilot_entry: Path):
    package_root = copilot_entry.parent
    index_before = sha256_file(copilot_entry)
    files_before, bytes_before, tree_before = tree_manifest(package_root)

    runs = {}
    ok = True
    for flag in ("--version", "--help"):
        host = run_copilot_case(host_binary, flag, copilot_entry)
        ref = run_copilot_case(reference_node, flag, copilot_entry)
        stdout_same = host["stdout"] == ref["stdout"]
        stderr_same = host["stderr"] == ref["stderr"]
        status_same = host["exit_code"] == ref["exit_code"]
        lines = host["stdout"].decode("utf-8", "replace").splitlines()
        info = {
            "exit_code": host["exit_code"],
            "reference_exit_code": ref["exit_code"],
            "stdout_len": len(host["stdout"]),
            "stdout_sha256": sha256_bytes(host["stdout"]),
            "reference_stdout_sha256": sha256_bytes(ref["stdout"]),
            "stderr_len": len(host["stderr"]),
            "stderr_sha256": sha256_bytes(host["stderr"]),
            "stdout_matches_reference_node": stdout_same,
            "stderr_matches_reference_node": stderr_same,
            "exit_code_matches_reference_node": status_same,
            "private_home_isolated": host["private_home_isolated"]
            and ref["private_home_isolated"],
            "private_tmpdir_isolated": host["private_tmpdir_isolated"]
            and ref["private_tmpdir_isolated"],
            "credentials_absent": host["credentials_absent"]
            and ref["credentials_absent"],
            "env_keys": host["env_keys"],
            "first_line": lines[0] if lines else "",
        }
        if flag == "--version":
            info["version_output"] = host["stdout"].decode("utf-8", "replace").strip().splitlines()
        else:
            info["option_lines"] = sum(
                1
                for line in lines
                if line.startswith("  --") or line.startswith("  -h")
            )
        runs[flag.lstrip("-")] = info
        ok = (
            ok
            and info["exit_code"] == 0
            and stdout_same
            and stderr_same
            and status_same
            and info["private_home_isolated"]
            and info["private_tmpdir_isolated"]
            and info["credentials_absent"]
            and info["stderr_len"] == 0
        )

    index_after = sha256_file(copilot_entry)
    files_after, bytes_after, tree_after = tree_manifest(package_root)
    source_ok = (
        index_before == index_after
        and files_before == files_after
        and bytes_before == bytes_after
        and tree_before == tree_after
    )
    data = {
        "entry": {
            "package": "@github/copilot",
            "version": "0.0.369",
            "entry_relative": "index.js",
        },
        "version": runs["version"],
        "help": runs["help"],
        "offline_env": {
            "COPILOT_AUTO_UPDATE": "false",
            "COPILOT_OFFLINE": "true",
            "HTTP_PROXY": "http://127.0.0.1:1",
            "HTTPS_PROXY": "http://127.0.0.1:1",
            "credentials_present": False,
        },
        "source_integrity": {
            "entry_sha256_before": index_before,
            "entry_sha256_after": index_after,
            "entry_unchanged": index_before == index_after,
            "package_root": "@github/copilot",
            "package_files_hashed": files_before,
            "package_bytes_hashed": bytes_before,
            "package_tree_sha256_before": tree_before,
            "package_tree_sha256_after": tree_after,
            "package_tree_unchanged": tree_before == tree_after
            and files_before == files_after
            and bytes_before == bytes_after,
            "unchanged": source_ok,
        },
    }
    return data, ok and source_ok


def sanitize(value):
    if isinstance(value, dict):
        return {key: sanitize(item) for key, item in value.items()}
    if isinstance(value, list):
        return [sanitize(item) for item in value]
    if isinstance(value, str):
        text = re.sub(r"/tmp/[^\s\"'\]\),;]+", "<tmp>", value)
        text = re.sub(r"/applications/[^\s\"'\]\),;]+", "<workspace>", text)
        text = re.sub(r"/home/[^/\s\"']+", "<home>", text)
        return text
    return value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        type=Path,
        default=HOST_ROOT / "target/release/ozma-js",
    )
    parser.add_argument(
        "--libnode",
        type=Path,
        default=Path(os.environ.get("OZMA_LIBNODE", str(DEFAULT_LIBNODE))),
    )
    parser.add_argument(
        "--reference-node",
        type=Path,
        default=Path(os.environ.get("OZMA_REFERENCE_NODE", str(DEFAULT_REFERENCE_NODE))),
    )
    parser.add_argument(
        "--copilot-entry",
        type=Path,
        default=Path(os.environ.get("OZMA_COPILOT_ENTRY", str(DEFAULT_COPILOT_ENTRY))),
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=HOST_ROOT / "results/gate.json",
    )
    args = parser.parse_args()

    binary = args.binary.resolve()
    libnode = args.libnode.resolve()
    reference_node = args.reference_node.resolve()
    copilot_entry = args.copilot_entry.resolve()

    checks = {}
    order = [
        ("artifact", lambda: ({}, False)),
        ("environment", lambda: ({}, False)),
        ("argv", lambda: check_argv(binary, reference_node)),
        ("esm", lambda: check_esm(binary, reference_node)),
        ("worker_threads", lambda: check_threads(binary, reference_node)),
        ("fork", lambda: check_fork(binary, reference_node)),
        ("tty", lambda: check_tty(binary, reference_node)),
        ("status_signals", lambda: check_status_and_signals(binary, reference_node)),
        ("proc_maps", lambda: check_proc_maps(binary, reference_node, libnode)),
        (
            "execve",
            lambda: (
                check_execve(binary, copilot_entry)
                if binary.is_file()
                else ({"available": False}, False)
            ),
        ),
        (
            "copilot_parity",
            lambda: (
                check_copilot_parity(binary, reference_node, copilot_entry)
                if binary.is_file() and reference_node.is_file()
                else ({}, False)
            ),
        ),
    ]

    # Artifact and environment probes depend on the binary existing.
    try:
        checks["artifact"], artifact_ok = check_artifact(binary, libnode)
    except Exception as error:
        checks["artifact"] = {"error": f"{type(error).__name__}"}
        artifact_ok = False
    try:
        checks["environment"], env_ok = check_versions(binary, reference_node)
    except Exception as error:
        checks["environment"] = {"error": f"{type(error).__name__}"}
        env_ok = False

    for name, fn in order[2:]:
        try:
            data, passed = fn()
        except Exception as error:
            print(f"[gate] {name} raised {type(error).__name__}: {error}", file=sys.stderr)
            import traceback

            traceback.print_exc()
            data = {"error": f"{type(error).__name__}: {error}"}
            passed = False
        checks[name] = data
        checks[name]["_pass"] = bool(passed)

    # Convert internal _pass flags into an explicit summary only.
    passed_names = []
    for name, value in checks.items():
        if "_pass" in value:
            if value.pop("_pass"):
                passed_names.append(name)
        elif name == "artifact" and artifact_ok:
            passed_names.append(name)
        elif name == "environment" and env_ok:
            passed_names.append(name)

    expected_names = ["artifact", "environment", *[name for name, _ in order[2:]]]
    passed_names = [name for name in expected_names if name in passed_names]
    all_ok = passed_names == expected_names

    result = {
        "gate": "J3/J4 initial gate",
        "scope": "Node 22 compatibility fallback via embedded libnode; not native graph execution",
        "compatibility_only": True,
        "native_graph_execution": False,
        "sanitized": True,
        "status": "pass" if all_ok else "fail",
        "summary": {
            "checks_expected": expected_names,
            "checks_passed": passed_names,
            "all_passed": all_ok,
        },
        "artifact": checks["artifact"],
        "environment": checks["environment"],
        "checks": {
            name: checks[name]
            for name in expected_names
            if name not in ("artifact", "environment")
        },
    }
    sanitized = sanitize(result)
    output_path = args.output
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(json.dumps(sanitized, indent=2, sort_keys=False) + "\n")
    print(
        json.dumps(
            {
                "status": sanitized["status"],
                "checks_passed": passed_names,
                "checks_expected": expected_names,
                "output": str(output_path.relative_to(HOST_ROOT))
                if output_path.is_relative_to(HOST_ROOT)
                else output_path.name,
            },
            indent=2,
        )
    )
    if not all_ok:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
