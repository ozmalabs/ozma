#!/usr/bin/env python3
"""Qualification harness for the ozma-js selection/preload/dispatch integration.

This harness is intended to run only against the pinned, unmodified
@github/copilot/index.js entry in an isolated temporary HOME with no account or
credential environment.  It checks:

* enabled vs disabled selection modes vs direct host for byte-exact --help/--version
* real PTY startup, resize redraw, two Ctrl-C interrupts and clean exit
* /proc/<pid>/exe and /proc/<pid>/maps evidence for the host and dispatch addon
* required OZMA_JS_STATS with >0 calls during the PTY run
* separate untimed enabled --help diagnostic with OZMA_JS_ATTRIBUTION=1
  for the joint posix-path-v1 policy
* negative controls (missing addon and a changed dummy entry fixture)
* three alternating AB/BA pairs of peak whole-tree PSS and wall time for help
  and terminal workloads, reported without any performance-gain claim

Nothing here claims or synthesizes a speed or memory reduction.  Raw paired
observations are reported for the final integration run.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

try:
    import pexpect
    import psutil
except ImportError as exc:  # pragma: no cover - dependency error path
    raise SystemExit(f"qualification requires pexpect and psutil: {exc}")

ROOT = Path(__file__).resolve().parent
JS_RUNNER = ROOT.parent
DEFAULT_RUNNER = JS_RUNNER / "selection/target/release/ozma-run"
DEFAULT_HOST = JS_RUNNER / "host/target/release/ozma-js"
DEFAULT_PRELOAD = JS_RUNNER / "dispatch/preload.cjs"
DEFAULT_ADDON = JS_RUNNER / "dispatch/target/release/libozma_dispatch.so"
DEFAULT_ENTRY = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js"
)
CHANGED_ENTRY_FIXTURE = ROOT / "fixtures/changed_entry.mjs"
DEFAULT_OUTPUT = ROOT / "results/qualification.json"
PINNED_ENTRY_SHA256 = (
    "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf"
)
TEMP_BASE = Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else None

SELECTION_MARKER = "OZMA_JS_SELECTION"
STATS_MARKER = "OZMA_JS_STATS"
PROMPT = b"Confirm with number keys"
BENCH_ORDER_SEQUENCE = ("AB", "BA", "AB")
PSS_SAMPLE_INTERVAL_S = 0.002

CREDENTIAL_ENV_KEYS = {
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "COPILOT_GITHUB_TOKEN",
    "COPILOT_API_KEY",
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "GOOGLE_API_KEY",
    "SSH_AUTH_SOCK",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
}

ALLOWED_ENV_KEYS = (
    "HOME",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "PATH",
    "LANG",
    "TERM",
    "COPILOT_AUTO_UPDATE",
    "COPILOT_OFFLINE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
)


class MarkerError(ValueError):
    """Malformed wrapper stderr marker."""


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
            if not path.is_file() or path.is_symlink():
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


def create_isolated_run(prefix: str):
    """Create a disposable HOME/TMPDIR/work tree and an allow-listed env."""

    root = Path(
        tempfile.mkdtemp(
            prefix=prefix,
            dir=str(TEMP_BASE) if TEMP_BASE is not None else None,
        )
    )
    home = root / "home"
    work = root / "work"
    home.mkdir()
    work.mkdir()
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
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
    }
    return root, home, work, env


def cleanup_run(root: Path) -> None:
    try:
        import shutil

        shutil.rmtree(root, ignore_errors=True)
    except Exception:
        pass


def isolation_info(root: Path, home: Path, env: dict[str, str]) -> dict:
    root_real = root.resolve()
    home_real = home.resolve()
    return {
        "private_home_isolated": home_real.is_relative_to(root_real),
        "private_tmpdir_isolated": Path(env["TMPDIR"]).resolve().is_relative_to(
            root_real
        ),
        "credentials_absent": not (CREDENTIAL_ENV_KEYS & set(env)),
        "ambient_env_replaced": sorted(env.keys()) == sorted(ALLOWED_ENV_KEYS),
    }


def wrapper_command(
    runner: Path,
    host: Path,
    preload: Path,
    addon: Path,
    entry: Path,
    args: list[str],
    disable: bool = False,
):
    command = [
        str(runner),
        "--host",
        str(host),
        "--preload",
        str(preload),
        "--addon",
        str(addon),
        "--stats",
    ]
    if disable:
        command.append("--disable")
    command.extend([str(entry), *map(str, args)])
    return command


def direct_command(host: Path, entry: Path, args: list[str]):
    return [str(host), str(entry), *map(str, args)]


def _extract_named_objects(text: str, name: str):
    """Extract JSON objects following a marker and their removable spans."""

    objects = []
    spans = []
    decoder = json.JSONDecoder()
    pos = 0
    while True:
        index = text.find(name, pos)
        if index < 0:
            break
        cursor = index + len(name)
        while cursor < len(text) and text[cursor] in " \t\r\n":
            cursor += 1
        try:
            obj, end = decoder.raw_decode(text, cursor)
        except json.JSONDecodeError as exc:
            raise MarkerError(f"malformed {name} JSON") from exc
        if not isinstance(obj, dict):
            raise MarkerError(f"{name} payload is not a JSON object")
        objects.append(obj)

        line_start = text.rfind("\n", 0, index) + 1
        newline = text.find("\n", end)
        line_end = len(text) if newline < 0 else newline + 1
        if (
            not text[line_start:index].strip(" \t\r")
            and not text[end:line_end].strip(" \t\r\n")
        ):
            spans.append((line_start, line_end))
        else:
            spans.append((index, end))
        pos = end
    return objects, spans


def extract_markers(data: bytes):
    """Return selection objects, stats objects and stderr with markers removed."""

    text = data.decode("utf-8", "surrogateescape")
    selections, selection_spans = _extract_named_objects(text, SELECTION_MARKER)
    stats, stats_spans = _extract_named_objects(text, STATS_MARKER)
    spans = sorted(selection_spans + stats_spans, reverse=True)
    residual = text
    for start, end in spans:
        residual = residual[:start] + residual[end:]
    return (
        selections,
        stats,
        residual.encode("utf-8", "surrogateescape"),
    )


def validate_selection(obj: dict):
    if type(obj.get("selected")) is not bool:
        raise MarkerError("selection.selected must be a boolean")
    if not isinstance(obj.get("reason"), str):
        raise MarkerError("selection.reason must be a string")
    return {"selected": obj["selected"], "reason": obj["reason"]}


def validate_stats(obj: dict):
    result = {}
    for key in ("native_calls", "fallback_calls", "peak_scratch_bytes"):
        value = obj.get(key)
        if type(value) is not int or value < 0:
            raise MarkerError(f"stats.{key} must be a non-negative integer")
        result[key] = value
    return result


ATTRIBUTION_KEYS = (
    "direct_entry_calls",
    "direct_dirname_calls",
    "direct_basename_calls",
)


def validate_attribution(obj: dict):
    result = {}
    for key in ATTRIBUTION_KEYS:
        value = obj.get(key)
        if type(value) is not int or value < 0:
            raise MarkerError(f"stats.{key} must be a non-negative integer")
        result[key] = value
    return result


def check_mode_markers(
    mode: str,
    marker_bytes: bytes,
    *,
    require_stats: bool = False,
    require_calls: bool = False,
    require_attribution: bool = False,
):
    """Parse and validate markers for one enabled/disabled/direct invocation."""

    info = {
        "selection": None,
        "stats": None,
        "attribution": None,
        "stats_present": False,
        "issues": [],
    }
    try:
        selections, stats_list, residual = extract_markers(marker_bytes)
    except MarkerError as exc:
        info["issues"].append(str(exc))
        return info, marker_bytes

    if mode == "direct":
        if selections:
            info["issues"].append("direct host emitted OZMA_JS_SELECTION")
        if stats_list:
            info["issues"].append("direct host emitted OZMA_JS_STATS")
        return info, residual

    if len(selections) != 1:
        info["issues"].append(
            f"expected exactly 1 OZMA_JS_SELECTION marker, got {len(selections)}"
        )
    else:
        try:
            selection = validate_selection(selections[0])
            info["selection"] = selection
            expected = mode == "enabled"
            if selection["selected"] != expected:
                info["issues"].append(
                    f"selection.selected={selection['selected']!r}, "
                    f"expected {expected!r} for {mode}"
                )
        except MarkerError as exc:
            info["issues"].append(str(exc))

    info["stats_present"] = bool(stats_list)
    if len(stats_list) > 1:
        info["issues"].append(
            f"expected at most 1 OZMA_JS_STATS marker, got {len(stats_list)}"
        )
    elif stats_list:
        try:
            stats = validate_stats(stats_list[0])
            info["stats"] = stats
        except MarkerError as exc:
            info["issues"].append(str(exc))
        raw_stats = stats_list[0]
        has_attribution = any(key in raw_stats for key in ATTRIBUTION_KEYS)
        if require_attribution or has_attribution:
            try:
                info["attribution"] = validate_attribution(raw_stats)
            except MarkerError as exc:
                info["issues"].append(str(exc))

    if mode == "enabled" and require_stats:
        if len(stats_list) != 1:
            info["issues"].append(
                "OZMA_JS_STATS marker required when enabled with --stats"
            )
        elif info["stats"] is not None and require_calls:
            total = (
                info["stats"]["native_calls"] + info["stats"]["fallback_calls"]
            )
            if total <= 0:
                info["issues"].append(
                    "PTY enabled stats require native_calls + fallback_calls > 0"
                )
    if require_attribution and not stats_list:
        info["issues"].append(
            "OZMA_JS_STATS attribution fields required with OZMA_JS_ATTRIBUTION=1"
        )
    return info, residual


def run_command(command, env, cwd, timeout):
    start = time.perf_counter_ns()
    completed = subprocess.run(
        [str(part) for part in command],
        cwd=str(cwd),
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )
    elapsed_ms = (time.perf_counter_ns() - start) / 1_000_000
    return completed, elapsed_ms


def fast_proc_tree_pids(root_pid: int):
    """List a process tree quickly via /proc task children files."""

    pids = []
    seen = set()
    stack = [root_pid]
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        pids.append(pid)
        task_dir = Path(f"/proc/{pid}/task")
        try:
            task_entries = list(task_dir.iterdir())
        except OSError:
            continue
        for task in task_entries:
            try:
                text = (task / "children").read_text(encoding="utf-8")
            except OSError:
                continue
            for token in text.split():
                try:
                    child_pid = int(token)
                except ValueError:
                    continue
                if child_pid not in seen:
                    stack.append(child_pid)
    return pids


def unified_proc_tree_pids(root_pid: int):
    try:
        if not Path(f"/proc/{root_pid}").exists():
            return [root_pid]
    except OSError:
        return [root_pid]
    return fast_proc_tree_pids(root_pid)


def proc_pss_bytes(pid: int):
    try:
        with open(f"/proc/{pid}/smaps_rollup", encoding="utf-8") as stream:
            for line in stream:
                if line.startswith("Pss:"):
                    return int(line.split()[1]) * 1024
    except (OSError, ValueError, IndexError):
        pass
    try:
        return psutil.Process(pid).memory_full_info().pss
    except (psutil.Error, OSError):
        return 0


def proc_exe(pid: int):
    try:
        target = os.readlink(f"/proc/{pid}/exe")
        if target.endswith(" (deleted)"):
            target = target[: -len(" (deleted)")]
        return os.path.realpath(target)
    except OSError:
        return None


def unescape_maps_path(path: str) -> str:
    def replace(match):
        return chr(int(match.group(1), 8))

    return re.sub(r"\\([0-7]{3})", replace, path)


def read_proc_maps(pid: int):
    try:
        text = Path(f"/proc/{pid}/maps").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    paths = set()
    for line in text.splitlines():
        parts = line.split(maxsplit=5)
        if len(parts) == 6:
            path = parts[5].strip()
            if path.startswith("/"):
                path = unescape_maps_path(path)
                if path.endswith(" (deleted)"):
                    path = path[: -len(" (deleted)")]
                paths.add(path)
    return sorted(paths)


def inspect_host_process(root_pid: int, host: Path, addon: Path):
    host_real = os.path.realpath(str(host))
    addon_real = os.path.realpath(str(addon))
    addon_name = Path(addon).name
    pids = unified_proc_tree_pids(root_pid)
    exes = {pid: proc_exe(pid) for pid in pids}
    host_pids = [pid for pid, exe in exes.items() if exe == host_real]
    mapped_paths = set()
    for pid in host_pids:
        mapped_paths.update(read_proc_maps(pid))
    addon_mapped_paths = sorted(
        path
        for path in mapped_paths
        if os.path.realpath(path) == addon_real or Path(path).name == addon_name
    )
    libnode_mapped = any(
        Path(path).name.startswith("libnode.so") for path in mapped_paths
    )
    return {
        "host_process_count": len(host_pids),
        "same_executable": bool(host_pids)
        and all(exes[pid] == host_real for pid in host_pids),
        "same_executable_matches_host_binary": bool(host_pids),
        "addon_mapped": bool(addon_mapped_paths),
        "addon_mapping_matches_configured_path": all(
            os.path.realpath(path) == addon_real for path in addon_mapped_paths
        )
        if addon_mapped_paths
        else None,
        "addon_mapped_basenames": sorted(
            {Path(path).name for path in addon_mapped_paths}
        ),
        "libnode_mapped": libnode_mapped,
        "process_exe_basenames": sorted(
            {Path(exe).name for exe in exes.values() if exe}
        ),
    }


def whole_tree_pss_bytes(root_pid: int):
    if not Path(f"/proc/{root_pid}").exists():
        return 0, 0
    pids = fast_proc_tree_pids(root_pid)
    total = 0
    alive = 0
    for pid in pids:
        pss = proc_pss_bytes(pid)
        if pss > 0:
            total += pss
            alive += 1
    return total, alive


class TreePssMonitor:
    def __init__(self, root_pid: int, interval: float = PSS_SAMPLE_INTERVAL_S):
        self.root_pid = root_pid
        self.interval = interval
        self.peak_bytes = 0
        self.samples = 0
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)

    def _sample(self):
        pss, alive = whole_tree_pss_bytes(self.root_pid)
        if alive > 0 and pss > 0:
            self.samples += 1
            if pss > self.peak_bytes:
                self.peak_bytes = pss

    def start(self):
        self._sample()
        self._thread.start()

    def _run(self):
        while not self._stop.wait(self.interval):
            self._sample()

    def stop(self):
        self._stop.set()
        self._thread.join(timeout=2)
        return self.peak_bytes, self.samples


class OutputCollector:
    def __init__(self):
        self.chunks = []

    def write(self, data):
        if isinstance(data, str):
            data = data.encode("utf-8", "replace")
        self.chunks.append(data)
        return len(data)

    def flush(self):
        return None

    def getvalue(self):
        return b"".join(self.chunks)


def run_pty_probe(
    mode: str,
    command,
    host: Path,
    addon: Path,
    *,
    prompt_timeout: float = 20.0,
):
    root, home, work, env = create_isolated_run(f"ozma-js-qual-pty-{mode}-")
    collector = OutputCollector()
    result = {
        "mode": mode,
        "confirmation": False,
        "resize_redrew_prompt": False,
        "interrupts_to_exit": None,
        "exit_status": None,
        "signal": None,
    }
    iso = isolation_info(root, home, env)
    result["isolation"] = iso
    child = None
    try:
        child = pexpect.spawn(
            str(command[0]),
            [str(part) for part in command[1:]],
            env=env,
            cwd=str(work),
            dimensions=(40, 120),
            timeout=prompt_timeout,
            maxread=65536,
            encoding=None,
        )
        child.logfile_read = collector
        try:
            ready = (
                child.expect([PROMPT, pexpect.EOF, pexpect.TIMEOUT], timeout=prompt_timeout)
                == 0
            )
            result["confirmation"] = ready
            if ready:
                result.update(inspect_host_process(child.pid, host, addon))
                pss, _alive = whole_tree_pss_bytes(child.pid)
                result["startup_tree_pss_kib"] = pss // 1024
                child.setwinsize(32, 100)
                result["resize_redrew_prompt"] = (
                    child.expect([PROMPT, pexpect.EOF, pexpect.TIMEOUT], timeout=3)
                    == 0
                )
                for count in (1, 2):
                    child.sendcontrol("c")
                    if (
                        child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=1)
                        == 0
                    ):
                        result["interrupts_to_exit"] = count
                        break
        finally:
            child.close(force=True)
        result["exit_status"] = child.exitstatus
        result["signal"] = child.signalstatus
    except Exception as exc:  # keep evidence even when startup times out
        result["exception"] = f"{type(exc).__name__}: {exc}"
    finally:
        if child is not None:
            try:
                child.close(force=True)
            except Exception:
                pass
        transcript = collector.getvalue()
        if mode == "enabled":
            marker_info, _residual = check_mode_markers(
                mode, transcript, require_stats=True, require_calls=True
            )
        else:
            marker_info, _residual = check_mode_markers(mode, transcript)
        result["markers"] = marker_info
        cleanup_run(root)
    return result


def check_help_version(
    args,
    *,
    isolation_violations: list,
    issues: list,
):
    cases = {}
    baselines = {}
    overall_ok = True
    for flag_name, flag in (("help", "--help"), ("version", "--version")):
        mode_results = {}
        for mode in ("direct", "disabled", "enabled"):
            if mode == "direct":
                cmd = direct_command(args.host, args.entry, [flag])
            else:
                cmd = wrapper_command(
                    args.runner,
                    args.host,
                    args.preload,
                    args.addon,
                    args.entry,
                    [flag],
                    disable=mode == "disabled",
                )
            root, home, work, env = create_isolated_run(
                f"ozma-js-qual-{flag_name}-{mode}-"
            )
            iso = isolation_info(root, home, env)
            if not all(iso.values()):
                isolation_violations.append(f"{flag_name}/{mode}: {iso}")
            try:
                completed, elapsed_ms = run_command(
                    cmd, env, work, timeout=args.timeout
                )
            finally:
                cleanup_run(root)
            marker_info, residual = check_mode_markers(
                mode,
                completed.stderr,
                require_stats=(mode == "enabled"),
            )
            if (
                b"OZMA_JS_SELECTION" in completed.stdout
                or b"OZMA_JS_STATS" in completed.stdout
            ):
                marker_info["issues"].append("wrapper marker found on stdout")
            entry = {
                "exit_code": completed.returncode,
                "stdout_len": len(completed.stdout),
                "stdout_sha256": sha256_bytes(completed.stdout),
                "stderr_len": len(completed.stderr),
                "residual_stderr_len": len(residual),
                "residual_stderr_sha256": sha256_bytes(residual),
                "elapsed_ms": round(elapsed_ms, 3),
                "selection": marker_info["selection"],
                "stats": marker_info["stats"],
                "stats_present": marker_info["stats_present"],
                "issues": list(marker_info["issues"]),
                "isolation": iso,
            }
            if completed.returncode != 0:
                entry["issues"].append(f"exit_code={completed.returncode}")
            mode_results[mode] = {
                "public": entry,
                "stdout": completed.stdout,
                "residual_stderr": residual,
            }

        direct = mode_results["direct"]["public"]
        direct_stdout = mode_results["direct"]["stdout"]
        direct_residual = mode_results["direct"]["residual_stderr"]
        outputs_equal = all(
            item["stdout"] == direct_stdout
            for item in mode_results.values()
        )
        residual_equal = all(
            item["residual_stderr"] == direct_residual
            for item in mode_results.values()
        )
        statuses_equal = all(
            item["public"]["exit_code"] == 0 for item in mode_results.values()
        )
        for mode, item in mode_results.items():
            if item["public"]["issues"]:
                issues.append(
                    f"help/version {flag_name} {mode}: "
                    + "; ".join(item["public"]["issues"])
                )
        if not outputs_equal:
            issues.append(f"{flag_name} stdout is not byte-exact across modes")
        if not residual_equal:
            issues.append(
                f"{flag_name} residual stderr is not byte-exact across modes"
            )
        if not statuses_equal:
            issues.append(f"{flag_name} does not exit 0 in every mode")
        case_ok = (
            outputs_equal
            and residual_equal
            and statuses_equal
            and all(
                not item["public"]["issues"] for item in mode_results.values()
            )
        )
        public_modes = {
            mode: item["public"] for mode, item in mode_results.items()
        }
        summary = {
            "flag": flag,
            "pass": case_ok,
            "modes": public_modes,
            "byte_exact": {
                "stdout_equal_across_modes": outputs_equal,
                "residual_stderr_equal_across_modes": residual_equal,
                "exit_codes_equal_and_zero": statuses_equal,
            },
            "identity_hashes": {
                "stdout_sha256": direct["stdout_sha256"],
                "residual_stderr_sha256": direct["residual_stderr_sha256"],
            },
        }
        if flag == "--version":
            summary["version_line"] = (
                direct_output_line(mode_results["direct"]["stdout"])
            )
        else:
            lines = mode_results["direct"]["stdout"].decode(
                "utf-8", "replace"
            ).splitlines()
            summary["option_line_count"] = sum(
                1
                for line in lines
                if line.startswith("  --") or line.startswith("  -h")
            )
        cases[flag_name] = summary
        baselines[flag_name] = {
            "stdout": mode_results["direct"]["stdout"],
            "residual_stderr": mode_results["direct"]["residual_stderr"],
        }
        overall_ok = overall_ok and case_ok
    return {"pass": overall_ok, "cases": cases}, overall_ok, baselines


def direct_output_line(data: bytes) -> str:
    lines = data.decode("utf-8", "replace").splitlines()
    return lines[0][:200] if lines else ""


def check_attribution_diagnostic(
    args,
    help_baseline,
    *,
    isolation_violations: list,
    issues: list,
):
    """Untimed enabled --help diagnostic with OZMA_JS_ATTRIBUTION=1 only."""

    root, home, work, base_env = create_isolated_run(
        "ozma-js-qual-attribution-help-"
    )
    iso = isolation_info(root, home, base_env)
    if not all(iso.values()):
        isolation_violations.append(f"attribution/help: {iso}")
    diagnostic_env = dict(base_env)
    diagnostic_env["OZMA_JS_ATTRIBUTION"] = "1"
    command = wrapper_command(
        args.runner,
        args.host,
        args.preload,
        args.addon,
        args.entry,
        ["--help"],
        disable=False,
    )
    try:
        completed = subprocess.run(
            [str(part) for part in command],
            cwd=str(work),
            env=diagnostic_env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=args.timeout,
        )
    finally:
        cleanup_run(root)
    marker_info, residual = check_mode_markers(
        "enabled",
        completed.stderr,
        require_stats=True,
        require_attribution=True,
    )
    diagnostic_issues = list(marker_info["issues"])
    if (
        b"OZMA_JS_SELECTION" in completed.stdout
        or b"OZMA_JS_STATS" in completed.stdout
    ):
        diagnostic_issues.append("wrapper marker found on stdout")
    if completed.returncode != 0:
        diagnostic_issues.append(f"exit_code={completed.returncode}")
    baseline_stdout = help_baseline["stdout"] if help_baseline else b""
    baseline_stderr = help_baseline["residual_stderr"] if help_baseline else b""
    stdout_matches = help_baseline is not None and completed.stdout == baseline_stdout
    residual_matches = help_baseline is not None and residual == baseline_stderr
    if not stdout_matches:
        diagnostic_issues.append(
            "attribution --help stdout differs from direct host"
        )
    if not residual_matches:
        diagnostic_issues.append(
            "attribution --help residual stderr differs from direct host"
        )
    stats = marker_info["stats"]
    attribution = marker_info["attribution"]
    constraints = {
        "direct_entry_calls_positive": False,
        "direct_dirname_calls_positive": False,
        "direct_basename_calls_nonnegative": False,
        "dirname_plus_basename_equals_entry": False,
        "entry_not_above_native_calls": False,
    }
    if attribution is not None and stats is not None:
        entry = attribution["direct_entry_calls"]
        dirname = attribution["direct_dirname_calls"]
        basename = attribution["direct_basename_calls"]
        constraints = {
            "direct_entry_calls_positive": entry > 0,
            "direct_dirname_calls_positive": dirname > 0,
            "direct_basename_calls_nonnegative": basename >= 0,
            "dirname_plus_basename_equals_entry": dirname + basename == entry,
            "entry_not_above_native_calls": entry <= stats["native_calls"],
        }
    for name, passed in constraints.items():
        if not passed:
            diagnostic_issues.append(f"{name}=false")
    for issue in diagnostic_issues:
        issues.append(f"attribution diagnostic: {issue}")
    public = {
        "pass": not diagnostic_issues,
        "timed": False,
        "policy": "posix-path-v1",
        "same_cli": True,
        "env": {"OZMA_JS_ATTRIBUTION": "1"},
        "exit_code": completed.returncode,
        "selection": marker_info["selection"],
        "stats": stats,
        "attribution": attribution,
        "constraints": constraints,
        "stdout_sha256": sha256_bytes(completed.stdout),
        "direct_help_stdout_sha256": sha256_bytes(baseline_stdout),
        "stdout_matches_direct_help_byte_exact": stdout_matches,
        "residual_stderr_matches_direct_help": residual_matches,
        "isolation": iso,
        "issues": diagnostic_issues,
    }
    return public, not diagnostic_issues


def check_pty_behaviour(
    args,
    *,
    isolation_violations: list,
    issues: list,
):
    modes = {}
    commands = {
        "direct": direct_command(args.host, args.entry, []),
        "disabled": wrapper_command(
            args.runner,
            args.host,
            args.preload,
            args.addon,
            args.entry,
            [],
            disable=True,
        ),
        "enabled": wrapper_command(
            args.runner,
            args.host,
            args.preload,
            args.addon,
            args.entry,
            [],
            disable=False,
        ),
    }
    for mode in ("enabled", "disabled", "direct"):
        result = run_pty_probe(mode, commands[mode], args.host, args.addon)
        iso = result.get("isolation", {})
        if not all(iso.values()):
            isolation_violations.append(f"pty/{mode}: {iso}")
        mode_issues = []
        for key in (
            "confirmation",
            "same_executable",
            "resize_redrew_prompt",
        ):
            if not result.get(key):
                mode_issues.append(f"{key}=false")
        if result.get("interrupts_to_exit") != 2:
            mode_issues.append(
                f"interrupts_to_exit={result.get('interrupts_to_exit')}"
            )
        if result.get("exit_status") != 0:
            mode_issues.append(f"exit_status={result.get('exit_status')}")
        if result.get("signal") is not None:
            mode_issues.append(f"signal={result.get('signal')}")
        if "exception" in result:
            mode_issues.append(result["exception"])
        if mode == "enabled":
            if not result.get("addon_mapped"):
                mode_issues.append("addon not mapped in enabled PTY")
            if not result.get("addon_mapping_matches_configured_path"):
                mode_issues.append("mapped addon path does not match configured path")
        else:
            if result.get("addon_mapped"):
                mode_issues.append("addon mapped outside enabled mode")
        marker_issues = result.get("markers", {}).get("issues", [])
        mode_issues.extend(marker_issues)
        result["issues"] = mode_issues
        modes[mode] = result
        for issue in mode_issues:
            issues.append(f"pty {mode}: {issue}")

    enabled_stats = modes["enabled"].get("markers", {}).get("stats") or {}
    total_calls = (
        enabled_stats.get("native_calls", 0)
        + enabled_stats.get("fallback_calls", 0)
    )
    stats_ok = (
        modes["enabled"].get("markers", {}).get("stats_present")
        and total_calls > 0
    )
    proc_maps_ok = (
        modes["enabled"].get("same_executable")
        and modes["disabled"].get("same_executable")
        and modes["direct"].get("same_executable")
        and modes["enabled"].get("addon_mapped")
        and not modes["disabled"].get("addon_mapped")
        and not modes["direct"].get("addon_mapped")
    )
    ok = (
        proc_maps_ok
        and stats_ok
        and all(not mode["issues"] for mode in modes.values())
    )
    return (
        {
            "pass": ok,
            "modes": modes,
            "proc_maps": {
                "same_executable_in_all_modes": bool(
                    modes["enabled"].get("same_executable")
                    and modes["disabled"].get("same_executable")
                    and modes["direct"].get("same_executable")
                ),
                "addon_mapped_only_enabled": bool(
                    modes["enabled"].get("addon_mapped")
                    and not modes["disabled"].get("addon_mapped")
                    and not modes["direct"].get("addon_mapped")
                ),
                "addon_configured_path_matched": bool(
                    modes["enabled"].get("addon_mapping_matches_configured_path")
                ),
            },
            "stats_required_calls": {
                "stats_present": bool(
                    modes["enabled"].get("markers", {}).get("stats_present")
                ),
                "native_calls": enabled_stats.get("native_calls"),
                "fallback_calls": enabled_stats.get("fallback_calls"),
                "total_calls": total_calls,
                "native_calls_positive": enabled_stats.get("native_calls", 0) > 0,
                "peak_scratch_bytes": enabled_stats.get("peak_scratch_bytes"),
                "calls_positive": total_calls > 0,
            },
        },
        ok,
    )


def check_negative_controls(args, *, isolation_violations: list, issues: list):
    # 1. Missing addon: keep the real pinned entry eligible, only remove addon.
    missing_root = Path(
        tempfile.mkdtemp(
            prefix="ozma-js-qual-missing-addon-",
            dir=str(TEMP_BASE) if TEMP_BASE is not None else None,
        )
    )
    missing_addon = missing_root / "missing" / "libozma_dispatch.so"
    root, home, work, env = create_isolated_run("ozma-js-qual-neg-missing-")
    iso = isolation_info(root, home, env)
    if not all(iso.values()):
        isolation_violations.append(f"negative/missing_addon: {iso}")
    try:
        cmd = wrapper_command(
            args.runner,
            args.host,
            args.preload,
            missing_addon,
            args.entry,
            ["--version"],
            disable=False,
        )
        completed, elapsed_ms = run_command(cmd, env, work, timeout=args.timeout)
    finally:
        cleanup_run(root)
    marker_info, residual = check_mode_markers("disabled", completed.stderr)
    missing_issues = list(marker_info["issues"])
    selection = marker_info.get("selection")
    if selection is None:
        missing_issues.append("missing selection marker")
    elif selection["selected"]:
        missing_issues.append("missing addon was selected")
    elif not selection["reason"].strip():
        missing_issues.append("selection.reason is empty")
    stats = marker_info.get("stats")
    if stats is not None:
        calls = stats["native_calls"] + stats["fallback_calls"]
        if calls != 0 or stats["peak_scratch_bytes"] != 0:
            missing_issues.append(
                "missing addon reported non-zero dispatch stats"
            )
    exit_class = "fallback" if completed.returncode == 0 else "fail_closed"
    if completed.returncode == 0:
        # A safe fallback must match the direct host byte-for-byte.
        direct_root, direct_home, direct_work, direct_env = create_isolated_run(
            "ozma-js-qual-neg-missing-direct-"
        )
        direct_iso = isolation_info(direct_root, direct_home, direct_env)
        if not all(direct_iso.values()):
            isolation_violations.append(f"negative/missing_addon/direct: {direct_iso}")
        try:
            direct, _ = run_command(
                direct_command(args.host, args.entry, ["--version"]),
                direct_env,
                direct_work,
                timeout=args.timeout,
            )
        finally:
            cleanup_run(direct_root)
        if completed.stdout != direct.stdout:
            missing_issues.append(
                "missing-addon fallback stdout differs from direct host"
            )
        if residual != direct.stderr:
            missing_issues.append(
                "missing-addon fallback stderr differs from direct host"
            )
        if completed.returncode != direct.returncode:
            missing_issues.append(
                "missing-addon fallback exit code differs from direct host"
            )
    else:
        if not residual.strip():
            missing_issues.append(
                "fail-closed missing addon produced no error diagnostic"
            )
    for issue in missing_issues:
        issues.append(f"negative missing_addon: {issue}")
    missing_public = {
        "pass": not missing_issues,
        "exit_code": completed.returncode,
        "exit_class": exit_class,
        "selection": selection,
        "stats": stats,
        "stdout_sha256": sha256_bytes(completed.stdout),
        "residual_stderr_sha256": sha256_bytes(residual),
        "elapsed_ms": round(elapsed_ms, 3),
        "isolation": iso,
        "issues": missing_issues,
    }
    cleanup_run(missing_root)

    # 2. Changed entry: independent dummy fixture, valid addon/preload/host.
    fixture = args.changed_entry
    root, home, work, env = create_isolated_run("ozma-js-qual-neg-entry-")
    iso = isolation_info(root, home, env)
    if not all(iso.values()):
        isolation_violations.append(f"negative/changed_entry: {iso}")
    try:
        wrapper, wrapper_ms = run_command(
            wrapper_command(
                args.runner,
                args.host,
                args.preload,
                args.addon,
                fixture,
                [],
                disable=False,
            ),
            env,
            work,
            timeout=args.timeout,
        )
    finally:
        cleanup_run(root)
    direct_root, direct_home, direct_work, direct_env = create_isolated_run(
        "ozma-js-qual-neg-entry-direct-"
    )
    direct_iso = isolation_info(direct_root, direct_home, direct_env)
    if not all(direct_iso.values()):
        isolation_violations.append(
            f"negative/changed_entry/direct: {direct_iso}"
        )
    try:
        direct, _ = run_command(
            direct_command(args.host, fixture, []),
            direct_env,
            direct_work,
            timeout=args.timeout,
        )
    finally:
        cleanup_run(direct_root)
    entry_marker_info, entry_residual = check_mode_markers(
        "disabled", wrapper.stderr
    )
    entry_issues = list(entry_marker_info["issues"])
    selection = entry_marker_info.get("selection")
    if selection is None:
        entry_issues.append("missing selection marker")
    elif selection["selected"]:
        entry_issues.append("changed dummy entry was selected")
    elif not selection["reason"].strip():
        entry_issues.append("selection.reason is empty")
    stats = entry_marker_info.get("stats")
    if stats is not None:
        if stats["native_calls"] + stats["fallback_calls"] != 0:
            entry_issues.append(
                "changed entry reported non-zero dispatch calls while not selected"
            )
    if direct.returncode != 0:
        entry_issues.append(
            f"direct host on dummy fixture exit_code={direct.returncode}"
        )
    if wrapper.returncode == 0:
        entry_exit_class = "fallback"
        if wrapper.stdout != direct.stdout:
            entry_issues.append(
                "changed entry fallback stdout differs from direct host"
            )
        if entry_residual != direct.stderr:
            entry_issues.append(
                "changed entry fallback stderr differs from direct host"
            )
    else:
        entry_exit_class = "fail_closed"
        if not entry_residual.strip():
            entry_issues.append(
                "fail-closed changed entry produced no error diagnostic"
            )
    if args.entry_sha256 == sha256_file(fixture):
        entry_issues.append("dummy fixture hash equals pinned entry hash")
    for issue in entry_issues:
        issues.append(f"negative changed_entry: {issue}")
    entry_public = {
        "pass": not entry_issues,
        "exit_code": wrapper.returncode,
        "exit_class": entry_exit_class,
        "direct_exit_code": direct.returncode,
        "fixture_sha256": sha256_file(fixture),
        "fixture_differs_from_pinned_entry": args.entry_sha256
        != sha256_file(fixture),
        "selection": selection,
        "stats": stats,
        "stdout_sha256": sha256_bytes(wrapper.stdout),
        "direct_stdout_sha256": sha256_bytes(direct.stdout),
        "stdout_matches_direct_byte_exact": wrapper.stdout == direct.stdout,
        "residual_stderr_matches_direct": entry_residual == direct.stderr,
        "elapsed_ms": round(wrapper_ms, 3),
        "isolation": iso,
        "issues": entry_issues,
    }
    ok = missing_public["pass"] and entry_public["pass"]
    return (
        {
            "pass": ok,
            "missing_addon": missing_public,
            "changed_entry": entry_public,
        },
        ok,
    )


def measure_help_run(command, env, cwd, timeout):
    start = time.perf_counter_ns()
    proc = subprocess.Popen(
        [str(part) for part in command],
        cwd=str(cwd),
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    monitor = TreePssMonitor(proc.pid)
    monitor.start()
    try:
        stdout, stderr = proc.communicate(timeout=timeout)
        exit_code = proc.returncode
    except subprocess.TimeoutExpired:
        proc.kill()
        stdout, stderr = proc.communicate()
        exit_code = proc.returncode
    end = time.perf_counter_ns()
    peak_bytes, samples = monitor.stop()
    return {
        "stdout": stdout,
        "stderr": stderr,
        "exit_code": exit_code,
        "wall_ms": (end - start) / 1_000_000,
        "peak_tree_pss_bytes": peak_bytes,
        "pss_samples": samples,
    }


def measure_terminal_run(command, env, cwd, timeout_prompt=20.0):
    collector = OutputCollector()
    start = time.perf_counter_ns()
    result = {
        "confirmation": False,
        "resize_redrew_prompt": False,
        "interrupts_to_exit": None,
        "exit_status": None,
        "signal": None,
        "exception": None,
    }
    child = None
    monitor = None
    try:
        child = pexpect.spawn(
            str(command[0]),
            [str(part) for part in command[1:]],
            env=env,
            cwd=str(cwd),
            dimensions=(40, 120),
            timeout=timeout_prompt,
            maxread=65536,
            encoding=None,
        )
        child.logfile_read = collector
        monitor = TreePssMonitor(child.pid)
        monitor.start()
        if (
            child.expect([PROMPT, pexpect.EOF, pexpect.TIMEOUT], timeout=timeout_prompt)
            == 0
        ):
            result["confirmation"] = True
            child.setwinsize(32, 100)
            result["resize_redrew_prompt"] = (
                child.expect([PROMPT, pexpect.EOF, pexpect.TIMEOUT], timeout=3)
                == 0
            )
            for count in (1, 2):
                child.sendcontrol("c")
                if child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=1) == 0:
                    result["interrupts_to_exit"] = count
                    break
    except Exception as exc:
        result["exception"] = f"{type(exc).__name__}: {exc}"
    finally:
        if child is not None:
            try:
                child.close(force=True)
            except Exception:
                pass
            result["exit_status"] = child.exitstatus
            result["signal"] = child.signalstatus
        end = time.perf_counter_ns()
        if monitor is not None:
            peak_bytes, samples = monitor.stop()
        else:
            peak_bytes, samples = 0, 0
        result["wall_ms"] = (end - start) / 1_000_000
        result["peak_tree_pss_bytes"] = peak_bytes
        result["pss_samples"] = samples
        result["transcript_bytes"] = collector.getvalue()
    return result


def measure_benchmark_run(workload: str, mode: str, args):
    """Run one isolated measured invocation with one disposable HOME."""

    root, home, work, env = create_isolated_run(
        f"ozma-js-qual-bench-{workload}-{mode}-"
    )
    try:
        if mode == "enabled":
            command = wrapper_command(
                args.runner,
                args.host,
                args.preload,
                args.addon,
                args.entry,
                ["--help"] if workload == "help" else [],
                disable=False,
            )
        else:
            command = wrapper_command(
                args.runner,
                args.host,
                args.preload,
                args.addon,
                args.entry,
                ["--help"] if workload == "help" else [],
                disable=True,
            )
        if workload == "help":
            raw = measure_help_run(command, env, work, args.timeout)
            marker_bytes = raw["stderr"]
            if mode == "enabled":
                marker_info, _ = check_mode_markers(
                    mode, marker_bytes, require_stats=True
                )
            else:
                marker_info, _ = check_mode_markers(mode, marker_bytes)
            record = {
                "workload": workload,
                "mode": mode,
                "exit_code": raw["exit_code"],
                "wall_ms": raw["wall_ms"],
                "peak_tree_pss_bytes": raw["peak_tree_pss_bytes"],
                "pss_samples": raw["pss_samples"],
                "selection": marker_info["selection"],
                "stats": marker_info["stats"],
                "issues": list(marker_info["issues"]),
            }
            if raw["exit_code"] != 0:
                record["issues"].append(f"exit_code={raw['exit_code']}")
        else:
            raw = measure_terminal_run(command, env, work)
            marker_info, _ = check_mode_markers(
                mode,
                raw["transcript_bytes"],
                require_stats=(mode == "enabled"),
            )
            issues = list(marker_info["issues"])
            if not raw["confirmation"]:
                issues.append("confirmation=false")
            if not raw["resize_redrew_prompt"]:
                issues.append("resize_redrew_prompt=false")
            if raw["interrupts_to_exit"] != 2:
                issues.append(
                    f"interrupts_to_exit={raw['interrupts_to_exit']}"
                )
            if raw["exit_status"] != 0:
                issues.append(f"exit_status={raw['exit_status']}")
            if raw["signal"] is not None:
                issues.append(f"signal={raw['signal']}")
            if raw["exception"]:
                issues.append(raw["exception"])
            record = {
                "workload": workload,
                "mode": mode,
                "exit_code": raw["exit_status"],
                "confirmation": raw["confirmation"],
                "resize_redrew_prompt": raw["resize_redrew_prompt"],
                "interrupts_to_exit": raw["interrupts_to_exit"],
                "signal": raw["signal"],
                "wall_ms": raw["wall_ms"],
                "peak_tree_pss_bytes": raw["peak_tree_pss_bytes"],
                "pss_samples": raw["pss_samples"],
                "selection": marker_info["selection"],
                "stats": marker_info["stats"],
                "issues": issues,
            }
        record["isolation"] = isolation_info(root, home, env)
        record["attribution_env_present"] = "OZMA_JS_ATTRIBUTION" in env
        if record["attribution_env_present"]:
            record["issues"].append(
                "OZMA_JS_ATTRIBUTION present in timed comparison run"
            )
        return record
    finally:
        cleanup_run(root)


def median(values):
    return statistics.median(values) if values else None


def check_benchmark(args, *, isolation_violations: list, issues: list):
    workloads = {}
    overall_ok = True
    for workload in ("help", "terminal"):
        pairs = []
        all_records = []
        for pair_index, order in enumerate(BENCH_ORDER_SEQUENCE, start=1):
            records = {}
            for role in order:
                mode = "enabled" if role == "A" else "disabled"
                record = measure_benchmark_run(workload, mode, args)
                if not all(record.get("isolation", {}).values()):
                    isolation_violations.append(
                        f"benchmark/{workload}/{pair_index}/{mode}: "
                        f"{record.get('isolation')}"
                    )
                if (
                    record["peak_tree_pss_bytes"] <= 0
                    or record["wall_ms"] <= 0
                    or record["pss_samples"] <= 0
                ):
                    record["issues"].append("missing positive PSS/wall samples")
                for issue in record["issues"]:
                    issues.append(
                        f"benchmark {workload} pair {pair_index} {mode}: {issue}"
                    )
                records[role] = record
                all_records.append(record)
            enabled = records["A"]
            disabled = records["B"]
            pairs.append(
                {
                    "pair": pair_index,
                    "order": order,
                    "enabled": {
                        "peak_tree_pss_bytes": enabled["peak_tree_pss_bytes"],
                        "wall_ms": round(enabled["wall_ms"], 3),
                        "pss_samples": enabled["pss_samples"],
                        "exit_code": enabled["exit_code"],
                    },
                    "disabled": {
                        "peak_tree_pss_bytes": disabled["peak_tree_pss_bytes"],
                        "wall_ms": round(disabled["wall_ms"], 3),
                        "pss_samples": disabled["pss_samples"],
                        "exit_code": disabled["exit_code"],
                    },
                    "enabled_minus_disabled": {
                        "peak_tree_pss_bytes": enabled["peak_tree_pss_bytes"]
                        - disabled["peak_tree_pss_bytes"],
                        "wall_ms": round(
                            enabled["wall_ms"] - disabled["wall_ms"], 3
                        ),
                    },
                }
            )
        enabled_records = [r for r in all_records if r["mode"] == "enabled"]
        disabled_records = [r for r in all_records if r["mode"] == "disabled"]
        paired_pss = [
            pair["enabled_minus_disabled"]["peak_tree_pss_bytes"]
            for pair in pairs
        ]
        paired_wall = [
            pair["enabled_minus_disabled"]["wall_ms"] for pair in pairs
        ]
        breakdown = None
        if workload == "terminal":
            breakdown = {
                "enabled": [
                    {
                        "confirmation": r["confirmation"],
                        "resize_redrew_prompt": r["resize_redrew_prompt"],
                        "interrupts_to_exit": r["interrupts_to_exit"],
                        "exit_code": r["exit_code"],
                    }
                    for r in enabled_records
                ],
                "disabled": [
                    {
                        "confirmation": r["confirmation"],
                        "resize_redrew_prompt": r["resize_redrew_prompt"],
                        "interrupts_to_exit": r["interrupts_to_exit"],
                        "exit_code": r["exit_code"],
                    }
                    for r in disabled_records
                ],
            }
        workload_ok = len(pairs) == 3 and all(
            not r["issues"]
            and not r["attribution_env_present"]
            and r["peak_tree_pss_bytes"] > 0
            and r["wall_ms"] > 0
            and r["pss_samples"] > 0
            for r in all_records
        )
        summary = {
            "pass": workload_ok,
            "pairs_completed": len(pairs),
            "order_sequence": list(BENCH_ORDER_SEQUENCE),
            "pairs": pairs,
            "medians": {
                "enabled_peak_tree_pss_bytes": median(
                    [r["peak_tree_pss_bytes"] for r in enabled_records]
                ),
                "disabled_peak_tree_pss_bytes": median(
                    [r["peak_tree_pss_bytes"] for r in disabled_records]
                ),
                "enabled_wall_ms": round(
                    median([r["wall_ms"] for r in enabled_records]) or 0.0, 3
                ),
                "disabled_wall_ms": round(
                    median([r["wall_ms"] for r in disabled_records]) or 0.0, 3
                ),
            },
            "paired_difference_enabled_minus_disabled": {
                "peak_tree_pss_bytes": paired_pss,
                "wall_ms": paired_wall,
            },
            "runs": [
                {
                    "workload": r["workload"],
                    "mode": r["mode"],
                    "exit_code": r["exit_code"],
                    "wall_ms": round(r["wall_ms"], 3),
                    "peak_tree_pss_bytes": r["peak_tree_pss_bytes"],
                    "pss_samples": r["pss_samples"],
                    "attribution_env_present": r["attribution_env_present"],
                    "selection": r["selection"],
                    "stats": r["stats"],
                }
                for r in all_records
            ],
        }
        if breakdown is not None:
            summary["terminal_behaviour"] = breakdown
        workloads[workload] = summary
        overall_ok = overall_ok and workload_ok

    return (
        {
            "pass": overall_ok,
            "method": {
                "roles": {
                    "A": "enabled via ozma-run --stats",
                    "B": "disabled via ozma-run --stats --disable",
                },
                "pairs_per_workload": 3,
                "pair_orders": list(BENCH_ORDER_SEQUENCE),
                "workloads": {
                    "help": "non-PTY --help under isolated temporary HOME",
                    "terminal": "PTY confirmation, resize to 32x100, two Ctrl-C interrupts, clean exit",
                },
                "peak_tree_pss": "sum of PSS over the launch process and all live descendants, sampled every 2 ms until exit",
                "wall": "monotonic time from launch to process exit/cleanup wait",
                "isolated_home_per_run": True,
                "attribution_env_absent_in_timing_comparisons": all(
                    not r["attribution_env_present"]
                    for summary in workloads.values()
                    for r in summary["runs"]
                )
                if workloads
                else True,
            },
            "workloads": workloads,
            "claims": {
                "performance_gain_claimed": False,
                "memory_reduction_claimed": False,
                "note": (
                    "Raw isolated observations from three alternating AB/BA pairs per workload. "
                    "No synthetic speedup, memory saving, or performance-gain claim is made; "
                    "paired differences are reported without significance testing."
                ),
            },
        },
        overall_ok,
    )


def precheck(args):
    checks = {}
    for label, path in (
        ("runner", args.runner),
        ("host", args.host),
        ("preload", args.preload),
        ("addon", args.addon),
        ("entry", args.entry),
        ("changed_entry_fixture", args.changed_entry),
    ):
        checks[f"{label}_present"] = path.is_file()
    for label, path in (
        ("runner", args.runner),
        ("host", args.host),
    ):
        checks[f"{label}_executable"] = path.is_file() and os.access(path, os.X_OK)
    if args.entry.is_file():
        entry_sha = sha256_file(args.entry)
    else:
        entry_sha = None
    checks["entry_sha256_before"] = entry_sha
    checks["entry_sha256_expected"] = args.entry_sha256
    checks["entry_sha256_matches_expected"] = (
        entry_sha is not None and entry_sha == args.entry_sha256
    )
    required = [
        "runner_present",
        "runner_executable",
        "host_present",
        "host_executable",
        "preload_present",
        "addon_present",
        "entry_present",
        "entry_sha256_matches_expected",
        "changed_entry_fixture_present",
    ]
    checks["pass"] = all(checks[key] for key in required)
    return checks, entry_sha


def sanitize(value, redactions=()):
    if isinstance(value, dict):
        return {
            key: sanitize(item, redactions) for key, item in value.items()
        }
    if isinstance(value, list):
        return [sanitize(item, redactions) for item in value]
    if isinstance(value, str):
        text = value
        for root in redactions:
            if root:
                text = text.replace(root, "<run>")
        text = re.sub(r"/tmp/[^\s\"'\]\),;]+", "<tmp>", text)
        text = re.sub(r"/applications/[^\s\"'\]\),;]+", "<workspace>", text)
        text = re.sub(r"/home/[^\s\"'\]\),;]+", "<home>", text)
        return text
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", type=Path, default=DEFAULT_RUNNER)
    parser.add_argument("--host", type=Path, default=DEFAULT_HOST)
    parser.add_argument("--preload", type=Path, default=DEFAULT_PRELOAD)
    parser.add_argument("--addon", type=Path, default=DEFAULT_ADDON)
    parser.add_argument("--entry", type=Path, default=DEFAULT_ENTRY)
    parser.add_argument(
        "--entry-sha256",
        default=PINNED_ENTRY_SHA256,
        help="expected SHA-256 of the real entry (override only for mock tests)",
    )
    parser.add_argument(
        "--changed-entry", type=Path, default=CHANGED_ENTRY_FIXTURE
    )
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--timeout", type=float, default=90.0)
    args = parser.parse_args(argv)

    for name in ("runner", "host", "preload", "addon", "entry", "changed_entry"):
        setattr(args, name, getattr(args, name).resolve())
    args.output = args.output.resolve()

    pre, entry_sha_before = precheck(args)
    if not pre["pass"]:
        report = {
            "schema": "ozma-js-qualification/v1",
            "overall_pass": False,
            "precheck": pre,
            "issues": ["precheck failed; integration not started"],
        }
        sanitized = sanitize(report)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(sanitized, indent=2) + "\n")
        print(json.dumps(sanitized, indent=2))
        return 1

    package_root = args.entry.parent
    tree_before = tree_manifest(package_root)
    fixture_sha = sha256_file(args.changed_entry)

    issues = []
    isolation_violations = []

    help_version, help_version_ok, help_baselines = check_help_version(
        args,
        isolation_violations=isolation_violations,
        issues=issues,
    )
    attribution_check, attribution_ok = check_attribution_diagnostic(
        args,
        help_baselines.get("help"),
        isolation_violations=isolation_violations,
        issues=issues,
    )
    pty_check, pty_ok = check_pty_behaviour(
        args,
        isolation_violations=isolation_violations,
        issues=issues,
    )
    negative_check, negative_ok = check_negative_controls(
        args,
        isolation_violations=isolation_violations,
        issues=issues,
    )
    benchmark_check, benchmark_ok = check_benchmark(
        args,
        isolation_violations=isolation_violations,
        issues=issues,
    )

    entry_sha_after = sha256_file(args.entry)
    tree_after = tree_manifest(package_root)
    source_ok = (
        entry_sha_before == entry_sha_after == args.entry_sha256
        and tree_before[0] == tree_after[0]
        and tree_before[1] == tree_after[1]
        and tree_before[2] == tree_after[2]
    )
    if not source_ok:
        issues.append("entry or package tree changed during qualification")
    if isolation_violations:
        issues.extend(
            f"isolation violation: {item}" for item in isolation_violations
        )

    overall_ok = (
        help_version_ok
        and attribution_ok
        and pty_ok
        and negative_ok
        and benchmark_ok
        and source_ok
        and not isolation_violations
    )
    report = {
        "schema": "ozma-js-qualification/v1",
        "overall_pass": overall_ok,
        "precheck": pre,
        "entry": {
            "sha256_expected": args.entry_sha256,
            "sha256_before": entry_sha_before,
            "sha256_after": entry_sha_after,
            "unchanged": entry_sha_before == entry_sha_after,
            "pinned_match": entry_sha_after == args.entry_sha256,
            "changed_entry_fixture_sha256": fixture_sha,
            "changed_entry_fixture_differs_from_pinned": fixture_sha
            != args.entry_sha256,
        },
        "source_integrity": {
            "package_files_before": tree_before[0],
            "package_files_after": tree_after[0],
            "package_bytes_before": tree_before[1],
            "package_bytes_after": tree_after[1],
            "package_tree_sha256_before": tree_before[2],
            "package_tree_sha256_after": tree_after[2],
            "package_tree_unchanged": tree_before == tree_after,
            "unchanged": source_ok,
        },
        "isolation": {
            "pass": not isolation_violations,
            "private_home_and_tmpdir_per_run": True,
            "ambient_env_replaced_by_allowlist": True,
            "credentials_absent": True,
            "allowed_env_keys": list(ALLOWED_ENV_KEYS),
            "offline_env": {
                "COPILOT_AUTO_UPDATE": "false",
                "COPILOT_OFFLINE": "true",
                "HTTP_PROXY": "http://127.0.0.1:1",
                "HTTPS_PROXY": "http://127.0.0.1:1",
            },
            "violations": isolation_violations,
        },
        "checks": {
            "help_version_byte_exact": help_version,
            "attribution_help_diagnostic": attribution_check,
            "pty_behaviour_proc_maps_stats": pty_check,
            "negative_controls": negative_check,
            "benchmark_peak_tree_pss_and_wall": benchmark_check,
        },
        "issues": issues,
    }
    redactions = []
    sanitized = sanitize(report, redactions)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(sanitized, indent=2) + "\n")
    print(json.dumps(sanitized, indent=2))
    return 0 if overall_ok else 1


if __name__ == "__main__":
    sys.exit(main())
