#!/usr/bin/env python3
"""Four-arm balanced Latin-square PTY residency factorial for packaged preview.

Usage:
    python3 factorial.py --out-dir ABS_BUILD_OUT

Runs the real pinned Copilot 0.0.369 entry through the packaged preview
layout (ozma-run + ozma-js + dispatch preload/addon) in four arms:

  baseline    : --disable
  native      : (no flags)
  low_memory  : --disable --low-memory
  combined    : --low-memory

Four balanced Williams order-4 Latin-square blocks give 16 PTY trials; each
arm appears once per position and each ordered adjacent pair appears once.
Every trial uses a fresh isolated disposable home/TMPDIR/cwd/XDG environment
with no credentials or approval input, the fail-closed preview_sandbox
no-network filter installed in the child before exec, the unaccepted trust
screen, a 2 second settle, whole-tree PSS/RSS/PSS_Anon sampling, PTY resize
redraw and double Ctrl-C clean exit. /proc/<pid>/maps validates the expected
dispatch-addon load state per arm without retaining any maps content.

The report written to results/factorial.json is sanitized: no terminal output,
source/transcript content, environment values, maps text, or temporary paths.
The pinned upstream application is an external real-world workload, not owned
by this project.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import shutil
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

import pexpect
import psutil

from copilot_pty import (
    CREDENTIAL_RE,
    EXPECTED_ENTRY_SHA256,
    PROMPT,
    make_environment,
    sha256_file,
    stats_summary,
    tree_memory,
)

ROOT = Path(__file__).resolve().parent
PREVIEW_SANDBOX_PATH = ROOT.parent / "preview" / "preview_sandbox.py"

ARMS = {
    "baseline": {
        "flags": ["--disable"],
        "expected_addon_mapped": False,
        "expected_selected": False,
        "expected_stats_line": False,
    },
    "native": {
        "flags": [],
        "expected_addon_mapped": True,
        "expected_selected": True,
        "expected_stats_line": True,
    },
    "low_memory": {
        "flags": ["--disable", "--low-memory"],
        "expected_addon_mapped": False,
        "expected_selected": False,
        "expected_stats_line": False,
    },
    "combined": {
        "flags": ["--low-memory"],
        "expected_addon_mapped": True,
        "expected_selected": True,
        "expected_stats_line": True,
    },
}

# Williams balanced Latin square, order 4:
#   1 2 4 3 / 2 3 1 4 / 3 4 2 1 / 4 1 3 2
# with 1=baseline, 2=native, 3=low_memory, 4=combined.
LATIN_ORDERS = [
    ("baseline", "native", "combined", "low_memory"),
    ("native", "low_memory", "baseline", "combined"),
    ("low_memory", "combined", "native", "baseline"),
    ("combined", "baseline", "low_memory", "native"),
]

SELECTION_RE = re.compile(rb"OZMA_JS_SELECTION (\{[^\r\n]*\})")
STATS_RE = re.compile(rb"OZMA_JS_STATS (\{[^\r\n]*\})")
ANSI_RE = re.compile(rb"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*(?:\x07|\x1b\\)")
SANDBOX_MODULE = None


def _install_sandbox_in_child() -> None:
    """Fail-closed no-network sandbox installed after fork, before exec."""
    try:
        if SANDBOX_MODULE is None:
            raise RuntimeError("preview_sandbox module was not loaded")
        SANDBOX_MODULE.install_no_network()
    except BaseException as exc:  # no child execution without the sandbox
        try:
            os.write(
                2,
                f"ozma residency factorial: sandbox setup failed: "
                f"{type(exc).__name__}\n".encode("ascii", "replace"),
            )
        except Exception:
            pass
        os._exit(125)


def load_preview_sandbox():
    global SANDBOX_MODULE
    if not PREVIEW_SANDBOX_PATH.is_file():
        raise FileNotFoundError(f"preview_sandbox.py not found: {PREVIEW_SANDBOX_PATH}")
    spec = importlib.util.spec_from_file_location(
        "ozma_preview_sandbox", str(PREVIEW_SANDBOX_PATH)
    )
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load preview_sandbox.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    # Fail early if libseccomp is missing; each child still installs fail-closed.
    module.load_libseccomp()
    SANDBOX_MODULE = module
    return module


def verify_build(out_dir: Path):
    out = out_dir.resolve(strict=True)
    if not out.is_dir():
        raise FileNotFoundError("--out-dir is not a directory")

    def require(relative: str, executable: bool = False) -> Path:
        path = out / relative
        if not path.is_file():
            raise FileNotFoundError(f"missing packaged preview artifact: {relative}")
        if executable and not os.access(path, os.X_OK):
            raise PermissionError(f"artifact is not executable: {relative}")
        return path.resolve(strict=True)

    paths = {
        "out": out,
        "runner": require("ozma-run", executable=True),
        "host": require("ozma-js", executable=True),
        "preload": require("dispatch/preload.cjs"),
        "addon": require("libozma_dispatch.so"),
        "entry": require("node_modules/@github/copilot/index.js"),
    }
    entry_sha = sha256_file(paths["entry"])
    if entry_sha != EXPECTED_ENTRY_SHA256:
        raise RuntimeError(
            "pinned Copilot entry SHA-256 mismatch in packaged preview output"
        )
    paths["hashes"] = {
        "ozma-run": sha256_file(paths["runner"]),
        "ozma-js": sha256_file(paths["host"]),
        "dispatch/preload.cjs": sha256_file(paths["preload"]),
        "libozma_dispatch.so": sha256_file(paths["addon"]),
        "node_modules/@github/copilot/index.js": entry_sha,
    }
    return paths


def build_argv(paths, arm_name: str):
    arm = ARMS[arm_name]
    return [
        str(paths["runner"]),
        "--host",
        str(paths["host"]),
        "--preload",
        str(paths["preload"]),
        "--addon",
        str(paths["addon"]),
        "--stats",
        *arm["flags"],
        str(paths["entry"]),
    ]


def _mapped_paths(pid: int):
    try:
        text = Path(f"/proc/{pid}/maps").read_text(encoding="utf-8", errors="replace")
    except (FileNotFoundError, ProcessLookupError, PermissionError, OSError):
        return None
    paths = []
    for line in text.splitlines():
        parts = line.split(maxsplit=5)
        if len(parts) != 6:
            continue
        mapped = parts[5].strip()
        if mapped.endswith(" (deleted)"):
            mapped = mapped[: -len(" (deleted)")]
        mapped = mapped.replace("\\040", " ")
        if mapped.startswith("/"):
            paths.append(mapped)
    return paths


def _path_is(mapped: str, expected: Path) -> bool:
    try:
        return os.path.realpath(mapped) == str(expected)
    except OSError:
        return False


def inspect_maps_and_isolation(pid: int, paths, home: Path, arm_name: str, env: dict):
    arm = ARMS[arm_name]
    mapped = _mapped_paths(pid)
    if mapped is None:
        return {
            "maps_readable": False,
            "dispatch_addon_mapped": False,
            "expected_dispatch_addon_mapped": arm["expected_addon_mapped"],
            "addon_mapping_matches_arm": False,
            "libnode_mapped": False,
        }
    addon_mapped = any(_path_is(item, paths["addon"]) for item in mapped)
    libnode_mapped = any(
        os.path.basename(item).startswith("libnode.so") for item in mapped
    )
    info = {
        "maps_readable": True,
        "dispatch_addon_mapped": addon_mapped,
        "expected_dispatch_addon_mapped": arm["expected_addon_mapped"],
        "addon_mapping_matches_arm": addon_mapped == arm["expected_addon_mapped"],
        "libnode_mapped": libnode_mapped,
    }

    try:
        status = Path(f"/proc/{pid}/status").read_text(
            encoding="utf-8", errors="replace"
        )
        seccomp_match = re.search(r"^Seccomp:\s*(\d+)\s*$", status, re.M)
        nnp_match = re.search(r"^NoNewPrivs:\s*(\d+)\s*$", status, re.M)
        seccomp_mode = int(seccomp_match.group(1)) if seccomp_match else None
        no_new_privs = nnp_match.group(1) == "1" if nnp_match else False
    except (FileNotFoundError, ProcessLookupError, PermissionError, OSError):
        seccomp_mode = None
        no_new_privs = False
    info["seccomp_mode"] = seccomp_mode
    info["no_new_privs"] = no_new_privs
    info["network_sandbox_active"] = seccomp_mode == 2 and no_new_privs

    try:
        raw = Path(f"/proc/{pid}/environ").read_bytes()
        keys = []
        env_map = {}
        for entry in raw.split(b"\0"):
            if b"=" not in entry:
                continue
            key, value = entry.split(b"=", 1)
            key_text = key.decode("utf-8", "replace")
            keys.append(key_text)
            env_map[key_text] = value.decode("utf-8", "replace")
        credential_keys = sorted(key for key in keys if CREDENTIAL_RE.search(key))
        home_value = env_map.get("HOME")
        home_isolated = bool(
            home_value and Path(home_value).resolve() == home.resolve()
        )
    except (FileNotFoundError, ProcessLookupError, PermissionError, OSError):
        credential_keys = None
        home_isolated = False
    spawn_credential_keys = sorted(key for key in env if CREDENTIAL_RE.search(key))
    info.update(
        {
            "credential_env_keys_in_spawn_env": spawn_credential_keys,
            "root_environ_credential_keys": credential_keys,
            "root_environ_home_isolated": home_isolated,
            "no_credentials": (
                not spawn_credential_keys
                and credential_keys == []
                and home_isolated
            ),
        }
    )
    return info


def sanitized_tree(snapshot):
    return {
        "process_count": snapshot["process_count"],
        "pss_kb": snapshot["pss_kb"],
        "rss_kb": snapshot["rss_kb"],
        "pss_anon_kb": snapshot["pss_anon_kb"],
        "pss_file_kb": snapshot["pss_file_kb"],
    }


def extract_markers(terminal: bytes):
    cleaned = ANSI_RE.sub(b"", terminal)
    selection = None
    preload_stats = None
    for match in SELECTION_RE.finditer(cleaned):
        try:
            parsed = json.loads(match.group(1).decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            continue
        if isinstance(parsed, dict):
            selection = {
                key: parsed.get(key)
                for key in ("selected", "reason")
                if key in parsed
            }
    for match in STATS_RE.finditer(cleaned):
        try:
            parsed = json.loads(match.group(1).decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            continue
        if isinstance(parsed, dict):
            keys = (
                "native_calls",
                "fallback_calls",
                "peak_scratch_bytes",
                "direct_entry_calls",
                "direct_dirname_calls",
                "direct_basename_calls",
            )
            preload_stats = {
                key: int(parsed[key])
                for key in keys
                if key in parsed and isinstance(parsed[key], (int, float))
            }
    return selection, preload_stats


def run_trial(
    paths,
    arm_name: str,
    block: int,
    position: int,
    trial_dir: Path,
    settle_seconds: float,
    prompt_timeout: float,
    command_timeout: float,
):
    arm = ARMS[arm_name]
    env, work, home, fresh_home_empty = make_environment(trial_dir)
    env = dict(env)
    env["NO_PROXY"] = ""
    spawn_credential_keys = sorted(key for key in env if CREDENTIAL_RE.search(key))
    command = build_argv(paths, arm_name)
    terminal = bytearray()

    def remember(data) -> None:
        if data:
            terminal.extend(data)
            if len(terminal) > 262144:
                del terminal[: len(terminal) - 262144]

    result = {
        "block": block,
        "position": position,
        "order": "".join(LATIN_ORDERS[block - 1]),
        "arm": arm_name,
        "flags": arm["flags"],
        "fresh_home_empty_before": fresh_home_empty,
        "credential_keys_in_spawn_env": spawn_credential_keys,
        "confirmation": False,
        "accepted_trust": False,
        "login_attempted": False,
        "keys_sent": [],
        "same_executable": False,
    }

    if spawn_credential_keys:
        result["failure_stage"] = "environment"
        return result

    started = time.monotonic()
    child = pexpect.spawn(
        command[0],
        command[1:],
        env=env,
        cwd=str(work),
        dimensions=(40, 120),
        timeout=prompt_timeout,
        maxread=65536,
        preexec_fn=_install_sandbox_in_child,
    )
    try:
        try:
            confirmation_index = child.expect(
                [PROMPT, pexpect.EOF, pexpect.TIMEOUT], timeout=prompt_timeout
            )
            remember(child.before)
            result["confirmation_latency_ms"] = round(
                (time.monotonic() - started) * 1000, 2
            )
            result["confirmation"] = confirmation_index == 0
            if confirmation_index != 0:
                result["failure_stage"] = "confirmation"
                result["confirmation_match"] = [
                    "prompt",
                    "eof",
                    "timeout",
                ][confirmation_index]
                return result

            proc = psutil.Process(child.pid)
            try:
                result["same_executable"] = Path(proc.exe()).samefile(paths["host"])
            except (psutil.Error, OSError):
                result["same_executable"] = False
            result["root_pid_matches_host"] = result["same_executable"]

            result["validation"] = inspect_maps_and_isolation(
                child.pid, paths, home, arm_name, env
            )

            at_confirmation = tree_memory(child.pid)
            result["at_confirmation"] = sanitized_tree(at_confirmation)
            time.sleep(settle_seconds)
            settled = tree_memory(child.pid)
            result["settled_after_2s"] = sanitized_tree(settled)
            result["settled_minus_confirmation"] = {
                "pss_kb": settled["pss_kb"] - at_confirmation["pss_kb"],
                "rss_kb": settled["rss_kb"] - at_confirmation["rss_kb"],
                "pss_anon_kb": (
                    settled["pss_anon_kb"] - at_confirmation["pss_anon_kb"]
                ),
            }

            resize_started = time.monotonic()
            child.setwinsize(32, 100)
            resize_index = child.expect(
                [PROMPT, pexpect.EOF, pexpect.TIMEOUT], timeout=3
            )
            remember(child.before)
            result["resize_redrew_prompt"] = resize_index == 0
            result["resize_redraw_latency_ms"] = (
                round((time.monotonic() - resize_started) * 1000, 2)
                if resize_index == 0
                else None
            )

            exit_started = time.monotonic()
            interrupts = None
            for count in (1, 2):
                child.sendcontrol("c")
                result["keys_sent"].append("C-c")
                exit_index = child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=1)
                remember(child.before)
                if exit_index == 0:
                    interrupts = count
                    result["exit_latency_ms"] = round(
                        (time.monotonic() - exit_started) * 1000, 2
                    )
                    break
                if time.monotonic() - started > command_timeout:
                    break
            result["interrupts_to_exit"] = interrupts
        finally:
            try:
                child.close(force=True)
            except Exception:
                pass
            result["exit_status"] = child.exitstatus
            result["signal"] = child.signalstatus
    finally:
        selection, preload_stats = extract_markers(bytes(terminal))
        result["selection"] = selection
        result["preload_stats"] = preload_stats
        result["selection_matches_arm"] = bool(
            selection is not None
            and selection.get("selected") is arm["expected_selected"]
        )
        result["preload_stats_matches_arm"] = (
            (preload_stats is not None) == arm["expected_stats_line"]
        )

    result["clean_exit"] = (
        result.get("confirmation") is True
        and result.get("resize_redrew_prompt") is True
        and result.get("interrupts_to_exit") == 2
        and result.get("exit_status") == 0
        and result.get("signal") is None
    )
    result["accepted_trust"] = False
    result["login_attempted"] = False
    return result


def metric_getter(metric):
    def get(trial):
        if metric in trial:
            return trial[metric]
        if metric == "process_count_confirmation":
            return trial.get("at_confirmation", {}).get("process_count")
        if metric == "process_count_settled":
            return trial.get("settled_after_2s", {}).get("process_count")
        for prefix, container in (
            ("confirmation_", "at_confirmation"),
            ("settled_minus_confirmation_", "settled_minus_confirmation"),
            ("settled_", "settled_after_2s"),
        ):
            if metric.startswith(prefix):
                return trial.get(container, {}).get(metric[len(prefix) :])
        return None

    return get


SUMMARY_METRICS = [
    "confirmation_latency_ms",
    "resize_redraw_latency_ms",
    "exit_latency_ms",
    "confirmation_pss_kb",
    "confirmation_rss_kb",
    "confirmation_pss_anon_kb",
    "confirmation_pss_file_kb",
    "settled_pss_kb",
    "settled_rss_kb",
    "settled_pss_anon_kb",
    "settled_pss_file_kb",
    "settled_minus_confirmation_pss_kb",
    "settled_minus_confirmation_rss_kb",
    "settled_minus_confirmation_pss_anon_kb",
    "process_count_confirmation",
    "process_count_settled",
]

DIFFERENCE_METRICS = [
    "confirmation_latency_ms",
    "resize_redraw_latency_ms",
    "exit_latency_ms",
    "confirmation_pss_kb",
    "confirmation_rss_kb",
    "confirmation_pss_anon_kb",
    "settled_pss_kb",
    "settled_rss_kb",
    "settled_pss_anon_kb",
    "settled_minus_confirmation_pss_kb",
]


def summarize(trials):
    summary = {}
    for arm_name in ARMS:
        selected = [trial for trial in trials if trial["arm"] == arm_name]
        arm_summary = {"trials": len(selected)}
        for metric in SUMMARY_METRICS:
            get = metric_getter(metric)
            arm_summary[metric] = stats_summary([get(trial) for trial in selected])
        summary[arm_name] = arm_summary
    return summary


def contrast(trials, positive_arm: str, negative_arm: str):
    by_block = {}
    for trial in trials:
        by_block.setdefault(trial["block"], {})[trial["arm"]] = trial
    contrasts = {}
    for metric in DIFFERENCE_METRICS:
        get = metric_getter(metric)
        values = []
        for block in sorted(by_block):
            pos = by_block[block].get(positive_arm)
            neg = by_block[block].get(negative_arm)
            if pos is None or neg is None:
                values.append(None)
                continue
            pv = get(pos)
            nv = get(neg)
            values.append(pv - nv if pv is not None and nv is not None else None)
        contrasts[metric] = stats_summary(values)
    return contrasts


def paired_contrasts(trials):
    return {
        "native_minus_baseline": contrast(trials, "native", "baseline"),
        "low_memory_minus_baseline": contrast(trials, "low_memory", "baseline"),
        "combined_minus_baseline": contrast(trials, "combined", "baseline"),
        "combined_minus_low_memory": contrast(trials, "combined", "low_memory"),
        "combined_minus_native": contrast(trials, "combined", "native"),
        "low_memory_minus_native": contrast(trials, "low_memory", "native"),
    }


def factorial_effects(trials):
    """2x2 within-block contrasts: dispatch, low-memory and interaction."""
    by_block = {}
    for trial in trials:
        by_block.setdefault(trial["block"], {})[trial["arm"]] = trial
    effects = {}
    for metric in DIFFERENCE_METRICS:
        get = metric_getter(metric)
        dispatch_default = []
        dispatch_lowmem = []
        lowmem_disabled = []
        lowmem_enabled = []
        interaction = []
        for block in sorted(by_block):
            arms = by_block[block]
            try:
                vals = {name: get(arms[name]) for name in ARMS}
            except KeyError:
                vals = {}
            if len(vals) != len(ARMS) or any(value is None for value in vals.values()):
                continue
            d0 = vals["native"] - vals["baseline"]
            d1 = vals["combined"] - vals["low_memory"]
            l0 = vals["low_memory"] - vals["baseline"]
            l1 = vals["combined"] - vals["native"]
            dispatch_default.append(d0)
            dispatch_lowmem.append(d1)
            lowmem_disabled.append(l0)
            lowmem_enabled.append(l1)
            interaction.append(d1 - d0)
        effects[metric] = {
            "dispatch_effect_default_memory": stats_summary(dispatch_default),
            "dispatch_effect_low_memory": stats_summary(dispatch_lowmem),
            "low_memory_effect_dispatch_disabled": stats_summary(lowmem_disabled),
            "low_memory_effect_dispatch_enabled": stats_summary(lowmem_enabled),
            "interaction_difference_of_differences": stats_summary(interaction),
        }
    return effects


def check_all(trials, entry_unchanged: bool, expected_trials: int):
    def all_trials(predicate):
        return bool(trials) and all(predicate(trial) for trial in trials)

    checks = {
        "entry_unchanged": entry_unchanged,
        "all_expected_trial_count": len(trials) == expected_trials,
        "all_confirmation_observed": all_trials(
            lambda t: t.get("confirmation") is True
        ),
        "all_same_executable": all_trials(
            lambda t: t.get("same_executable") is True
        ),
        "all_libnode_mapped": all_trials(
            lambda t: t.get("validation", {}).get("libnode_mapped") is True
        ),
        "all_addon_mapping_matches_arm": all_trials(
            lambda t: t.get("validation", {}).get("addon_mapping_matches_arm")
            is True
        ),
        "all_network_sandbox_active": all_trials(
            lambda t: t.get("validation", {}).get("network_sandbox_active")
            is True
        ),
        "all_no_credentials": all_trials(
            lambda t: t.get("validation", {}).get("no_credentials") is True
            and not t.get("credential_keys_in_spawn_env")
        ),
        "all_fresh_isolated_home": all_trials(
            lambda t: t.get("fresh_home_empty_before") is True
            and t.get("validation", {}).get("root_environ_home_isolated") is True
        ),
        "all_resize_redrew_prompt": all_trials(
            lambda t: t.get("resize_redrew_prompt") is True
        ),
        "all_double_ctrl_c_clean_exit": all_trials(
            lambda t: t.get("interrupts_to_exit") == 2
            and t.get("clean_exit") is True
            and t.get("exit_status") == 0
            and t.get("signal") is None
        ),
        "no_trust_accepted_or_login_attempted": all_trials(
            lambda t: t.get("accepted_trust") is False
            and t.get("login_attempted") is False
            and t.get("keys_sent") == ["C-c", "C-c"]
        ),
        "all_selection_matches_arm": all_trials(
            lambda t: t.get("selection_matches_arm") is True
        ),
        "all_preload_stats_presence_matches_arm": all_trials(
            lambda t: t.get("preload_stats_matches_arm") is True
        ),
    }
    checks["all_checks_passed"] = all(checks.values())
    return checks


def write_report(output: Path, report: dict) -> None:
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", type=Path, required=True)
    parser.add_argument(
        "--output", type=Path, default=ROOT / "results" / "factorial.json"
    )
    parser.add_argument("--settle-seconds", type=float, default=2.0)
    parser.add_argument("--prompt-timeout", type=float, default=15.0)
    parser.add_argument("--blocks", type=int, default=4)
    parser.add_argument("--keep-work", action="store_true")
    args = parser.parse_args()

    if args.blocks < 1 or args.blocks > len(LATIN_ORDERS):
        parser.error(f"--blocks must be between 1 and {len(LATIN_ORDERS)}")

    paths = verify_build(args.out_dir)
    load_preview_sandbox()

    base = Path("/tmp/opencode")
    if not base.is_dir():
        base = Path(tempfile.gettempdir())
    work_root = Path(tempfile.mkdtemp(prefix="ozma-residency-factorial-", dir=str(base)))
    trials = []
    error_info = None
    try:
        for block in range(1, args.blocks + 1):
            order = LATIN_ORDERS[block - 1]
            for position, arm_name in enumerate(order, start=1):
                print(
                    f"[factorial] block {block}/{args.blocks} position {position} "
                    f"arm={arm_name} flags={ARMS[arm_name]['flags']}",
                    file=sys.stderr,
                    flush=True,
                )
                trial_dir = work_root / f"block-{block:02d}-{position}-{arm_name}"
                try:
                    trial = run_trial(
                        paths,
                        arm_name,
                        block,
                        position,
                        trial_dir,
                        args.settle_seconds,
                        args.prompt_timeout,
                        60.0,
                    )
                except Exception as exc:
                    error_info = {
                        "stage": "trial",
                        "block": block,
                        "position": position,
                        "arm": arm_name,
                        "error_type": type(exc).__name__,
                    }
                    print(
                        f"[factorial] trial error {type(exc).__name__} at "
                        f"block {block} arm {arm_name}",
                        file=sys.stderr,
                        flush=True,
                    )
                    trial = {
                        "block": block,
                        "position": position,
                        "arm": arm_name,
                        "flags": ARMS[arm_name]["flags"],
                        "confirmation": False,
                        "accepted_trust": False,
                        "login_attempted": False,
                        "keys_sent": [],
                        "failure_stage": "exception",
                    }
                trials.append(trial)
                if not trial.get("confirmation") or not trial.get("clean_exit"):
                    error_info = error_info or {
                        "stage": "trial",
                        "block": block,
                        "position": position,
                        "arm": arm_name,
                        "error_type": trial.get("failure_stage", "incomplete"),
                    }
                    break
            if error_info is not None:
                break
    finally:
        if args.keep_work:
            print(f"kept work dir: {work_root}", file=sys.stderr)
        else:
            shutil.rmtree(work_root, ignore_errors=True)

    entry_sha_after = sha256_file(paths["entry"])
    entry_unchanged = entry_sha_after == EXPECTED_ENTRY_SHA256
    checks = check_all(trials, entry_unchanged, 4 * args.blocks)
    report = {
        "schema": "ozma.js_runner.residency.factorial/1",
        "scope": (
            "Four-arm balanced Latin-square PTY trust-screen residency factorial "
            "on packaged preview output; pinned upstream Copilot 0.0.369 entry "
            "is an external real-world workload, not owned by this project; "
            "synthetic/no content; sanitized"
        ),
        "sanitized": True,
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "artifacts": {
            "layout_verified": True,
            "entry_sha256_expected": EXPECTED_ENTRY_SHA256,
            "entry_sha256_before": paths["hashes"]["node_modules/@github/copilot/index.js"],
            "entry_sha256_after": entry_sha_after,
            "entry_unchanged": entry_unchanged,
            "files_sha256": paths["hashes"],
        },
        "design": {
            "blocks_run": args.blocks,
            "planned_blocks": 4,
            "arms_per_block": 4,
            "trials_completed": len(trials),
            "latin_square": (
                "Williams balanced order-4 Latin square: each arm once per "
                "position; every ordered adjacent pair once across 4 blocks"
            ),
            "orders": [list(order) for order in LATIN_ORDERS[: args.blocks]],
            "arm_definitions": {
                name: {
                    "flags": arm["flags"],
                    "expected_addon_mapped": arm["expected_addon_mapped"],
                    "expected_selected": arm["expected_selected"],
                    "expected_stats_line": arm["expected_stats_line"],
                }
                for name, arm in ARMS.items()
            },
            "command_shape": (
                "OUT/ozma-run --host OUT/ozma-js --preload "
                "OUT/dispatch/preload.cjs --addon OUT/libozma_dispatch.so "
                "--stats [arm flags] OUT/node_modules/@github/copilot/index.js"
            ),
            "settle_seconds": args.settle_seconds,
            "pty_dimensions_initial": [40, 120],
            "pty_dimensions_resize": [32, 100],
            "prompt_pattern": PROMPT.decode("ascii"),
            "memory_metric": (
                "sum of /proc/<pid>/smaps_rollup Pss/Rss/Pss_Anon/Pss_File over "
                "root and recursive process tree"
            ),
            "addon_validation": (
                "read /proc/<pid>/maps internally; report only booleans for "
                "dispatch addon and libnode mapping, no maps content"
            ),
            "network_isolation": (
                "preview/preview_sandbox.py install_no_network() in child "
                "preexec before execve (libseccomp + Landlock, fail closed); "
                "/proc status Seccomp mode 2 and NoNewPrivs recorded"
            ),
            "isolated_env": (
                "fresh disposable HOME/TMPDIR/cwd/XDG per trial via "
                "copilot_pty.make_environment; offline flags and closed "
                "loopback proxies; explicit env with no credential keys"
            ),
            "exit_sequence": (
                "unaccepted trust screen, 2s settle, resize/redraw, two Ctrl-C "
                "interrupts; no acceptance or login input"
            ),
            "no_content": (
                "sanitized report excludes terminal output, maps lines, "
                "environment values, temporary paths and application content"
            ),
            "startup_latency": "spawn to 'Confirm with number keys' match",
        },
        "summary": summarize(trials),
        "paired_contrasts": paired_contrasts(trials)
        if len(trials) == 4 * args.blocks
        else {},
        "factorial_effects": factorial_effects(trials),
        "checks": checks,
        "error": error_info,
        "trials": trials,
    }
    write_report(args.output, report)
    print(
        json.dumps(
            {
                "output": str(args.output),
                "trials_completed": len(trials),
                "checks": checks,
                "summary": {
                    arm: {
                        metric: (summary_metric or {}).get("median")
                        for metric, summary_metric in report["summary"][arm].items()
                        if isinstance(summary_metric, dict)
                        and metric
                        in (
                            "confirmation_latency_ms",
                            "confirmation_pss_kb",
                            "settled_pss_kb",
                            "confirmation_rss_kb",
                            "settled_rss_kb",
                            "confirmation_pss_anon_kb",
                            "settled_pss_anon_kb",
                        )
                    }
                    for arm in ARMS
                },
            },
            indent=2,
        )
    )
    if not checks["all_checks_passed"]:
        raise SystemExit(1)
    return 0


if __name__ == "__main__":
    sys.exit(main())
