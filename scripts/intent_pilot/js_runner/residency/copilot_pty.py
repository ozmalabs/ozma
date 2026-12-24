#!/usr/bin/env python3
"""Paired PTY trust-screen memory probe for the pinned Copilot 0.0.369 entry.

Uses the ../compare.py pexpect approach: spawn the real pinned upstream entry
in an isolated disposable PTY/home with no credentials, wait at the unaccepted
trust confirmation screen, sample whole-process-tree PSS/RSS at confirmation
and after a 2 second settle, resize/redraw the prompt, then send two Ctrl-C
interrupts and require a clean exit. Nothing is accepted, submitted or logged in.

The pinned upstream package is an external real-world workload, not owned by
this project; this directory only records the comparison.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import statistics
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

import pexpect
import psutil

from copilot_startup import (
    DEFAULT_ENTRY,
    DEFAULT_HOST,
    EXPECTED_ENTRY_SHA256,
    probe_flag_support,
    sha256_file,
)

ROOT = Path(__file__).resolve().parent
PROMPT = b"Confirm with number keys"
PAIR_ORDERS = [("A", "B"), ("B", "A")]  # alternating AB/BA across 6 pairs
CREDENTIAL_RE = re.compile(
    r"(TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|API[_-]?KEY|_KEY$|^GH_|^GITHUB_|^AZURE_|^AWS_)",
    re.I,
)


def _parse_kb(text: str, name: str):
    match = re.search(rf"^{re.escape(name)}:\s+(\d+)\s+kB$", text, re.M)
    return int(match.group(1)) if match else None


def read_pid_memory(pid: int):
    try:
        comm = Path(f"/proc/{pid}/comm").read_text(encoding="utf-8").strip()
        smaps = Path(f"/proc/{pid}/smaps_rollup").read_text(encoding="utf-8")
        status = Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
    except (FileNotFoundError, ProcessLookupError, PermissionError, OSError):
        return None
    pss = _parse_kb(smaps, "Pss")
    rss = _parse_kb(smaps, "Rss")
    if pss is None or rss is None:
        return None
    return {
        "pid": pid,
        "comm": comm,
        "pss_kb": pss,
        "rss_kb": rss,
        "pss_anon_kb": _parse_kb(smaps, "Pss_Anon"),
        "pss_file_kb": _parse_kb(smaps, "Pss_File"),
        "rss_hwm_kb": _parse_kb(status, "VmHWM"),
    }


def tree_memory(root_pid: int):
    pids = [root_pid]
    try:
        root = psutil.Process(root_pid)
        pids.extend(child.pid for child in root.children(recursive=True))
    except psutil.Error:
        pass
    seen = set()
    processes = []
    for pid in pids:
        if pid in seen:
            continue
        seen.add(pid)
        snapshot = read_pid_memory(pid)
        if snapshot is not None:
            processes.append(snapshot)
    processes.sort(key=lambda item: item["pid"])
    return {
        "process_count": len(processes),
        "pss_kb": sum(item["pss_kb"] for item in processes),
        "rss_kb": sum(item["rss_kb"] for item in processes),
        "pss_anon_kb": sum(item["pss_anon_kb"] or 0 for item in processes),
        "pss_file_kb": sum(item["pss_file_kb"] or 0 for item in processes),
        "processes": [
            {
                "pid": item["pid"],
                "comm": item["comm"],
                "pss_kb": item["pss_kb"],
                "rss_kb": item["rss_kb"],
                "pss_anon_kb": item["pss_anon_kb"],
                "pss_file_kb": item["pss_file_kb"],
            }
            for item in processes
        ],
    }


def make_environment(directory: Path):
    home = directory / "home"
    tmp = directory / "tmp"
    work = directory / "work"
    xdg = directory / "xdg"
    paths = [
        home,
        tmp,
        work,
        xdg / "config",
        xdg / "cache",
        xdg / "data",
        xdg / "state",
    ]
    for path in paths:
        path.mkdir(parents=True, exist_ok=True)
    fresh_home_empty = not any(home.iterdir())
    env = {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "PATH": "/usr/bin:/bin",
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "TZ": "UTC",
        "XDG_CONFIG_HOME": str(xdg / "config"),
        "XDG_CACHE_HOME": str(xdg / "cache"),
        "XDG_DATA_HOME": str(xdg / "data"),
        "XDG_STATE_HOME": str(xdg / "state"),
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "http_proxy": "http://127.0.0.1:1",
        "https_proxy": "http://127.0.0.1:1",
    }
    return env, work, home, fresh_home_empty


def run_trial(host: Path, entry: Path, condition: str, flags, trial_dir: Path, settle_seconds: float):
    directory = trial_dir
    env, work, home, fresh_home_empty = make_environment(directory)
    env_keys_with_credentials = sorted(key for key in env if CREDENTIAL_RE.search(key))
    command = [str(host), *flags, str(entry)]
    started = time.monotonic()
    child = pexpect.spawn(
        command[0],
        command[1:],
        env=env,
        cwd=str(work),
        dimensions=(40, 120),
        timeout=12,
        maxread=65536,
    )
    result = {
        "condition": condition,
        "flags": flags,
        "command": [str(host), *flags, str(entry)],
        "fresh_home_empty_before": fresh_home_empty,
        "credential_keys_in_spawn_env": env_keys_with_credentials,
        "no_credential_env_by_construction": not env_keys_with_credentials,
        "confirmation": False,
        "accepted_trust": False,
        "keys_sent": [],
        "same_executable": False,
        "libnode_mapped": False,
    }
    try:
        confirmation_index = child.expect([PROMPT, pexpect.EOF, pexpect.TIMEOUT])
        result["confirmation_latency_ms"] = round((time.monotonic() - started) * 1000, 2)
        result["confirmation"] = confirmation_index == 0
        if confirmation_index != 0:
            result["failure"] = {
                "stage": "confirmation",
                "matched": str(child.after),
                "before_tail": child.before[-500:] if child.before else "",
            }
            return result

        proc = psutil.Process(child.pid)
        result["same_executable"] = Path(proc.exe()).samefile(host)
        result["libnode_mapped"] = any(
            Path(mapping.path).name.startswith("libnode.so")
            for mapping in proc.memory_maps()
        )
        try:
            proc_env = proc.environ()
            result["root_environ_has_credentials"] = sorted(
                key for key in proc_env if CREDENTIAL_RE.search(key)
            )
            result["root_environ_home_matches_isolated_home"] = (
                proc_env.get("HOME") == str(home)
            )
            result["root_environ_keys"] = sorted(proc_env.keys())
        except (psutil.Error, OSError) as error:
            result["root_environ_error"] = str(error)

        result["at_confirmation"] = tree_memory(child.pid)
        time.sleep(settle_seconds)
        result["settled_after_2s"] = tree_memory(child.pid)
        result["settled_minus_confirmation_pss_kb"] = (
            result["settled_after_2s"]["pss_kb"]
            - result["at_confirmation"]["pss_kb"]
        )
        result["settled_minus_confirmation_rss_kb"] = (
            result["settled_after_2s"]["rss_kb"]
            - result["at_confirmation"]["rss_kb"]
        )

        child.setwinsize(32, 100)
        result["resize_redrew_prompt"] = (
            child.expect([PROMPT, pexpect.EOF, pexpect.TIMEOUT], timeout=3) == 0
        )
        interrupts = None
        for count in (1, 2):
            child.sendcontrol("c")
            result["keys_sent"].append("C-c")
            if child.expect([pexpect.EOF, pexpect.TIMEOUT], timeout=1) == 0:
                interrupts = count
                break
        result["interrupts_to_exit"] = interrupts
    finally:
        child.close(force=True)
    result["exit_status"] = child.exitstatus
    result["signal"] = child.signalstatus
    result["clean_exit"] = (
        result.get("exit_status") == 0
        and result.get("signal") is None
        and result.get("interrupts_to_exit") == 2
    )
    result["accepted_trust"] = False
    result["login_attempted"] = False
    return result


def stats_summary(values):
    values = [value for value in values if value is not None]
    if not values:
        return None
    mean = statistics.mean(values)
    return {
        "count": len(values),
        "median": round(statistics.median(values), 2),
        "mean": round(mean, 2),
        "min": round(min(values), 2),
        "max": round(max(values), 2),
        "range": round(max(values) - min(values), 2),
        "stdev": round(statistics.stdev(values), 2) if len(values) > 1 else 0.0,
        "values": [round(value, 2) for value in values],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=DEFAULT_HOST)
    parser.add_argument("--entry", type=Path, default=DEFAULT_ENTRY)
    parser.add_argument("--pairs", type=int, default=6)
    parser.add_argument("--settle-seconds", type=float, default=2.0)
    parser.add_argument(
        "--output", type=Path, default=ROOT / "results" / "copilot_pty.json"
    )
    parser.add_argument("--keep-work", action="store_true")
    args = parser.parse_args()

    host = args.host.resolve()
    entry = args.entry.resolve()
    if not host.is_file():
        raise FileNotFoundError(f"ozma-js host not found at {host}")
    if not entry.is_file():
        raise FileNotFoundError(f"pinned entry not found at {entry}")
    entry_sha_before = sha256_file(entry)
    if entry_sha_before != EXPECTED_ENTRY_SHA256:
        raise RuntimeError(
            f"pinned entry sha256 mismatch: {entry_sha_before} != {EXPECTED_ENTRY_SHA256}"
        )
    host_sha = sha256_file(host)
    support = probe_flag_support(host)
    if not support["supported"]:
        raise RuntimeError("--optimize-for-size is not supported by this host")

    base = Path("/tmp/opencode")
    if not base.is_dir():
        base = Path(tempfile.gettempdir())
    work_root = Path(tempfile.mkdtemp(prefix="ozma-copilot-pty-", dir=str(base)))
    conditions = {
        "A": ("default", []),
        "B": ("optimize-for-size", ["--optimize-for-size"]),
    }
    pairs = []
    trials = []
    try:
        for pair_index in range(1, args.pairs + 1):
            order = PAIR_ORDERS[(pair_index - 1) % len(PAIR_ORDERS)]
            pair_trials = {}
            for slot, condition in enumerate(order, start=1):
                label, flags = conditions[condition]
                print(
                    f"[copilot-pty] pair {pair_index}/{args.pairs} "
                    f"order={''.join(order)} slot={slot} "
                    f"{condition}={label}",
                    file=sys.stderr,
                    flush=True,
                )
                trial_dir = work_root / f"pair-{pair_index:02d}-{condition}"
                result = run_trial(
                    host, entry, condition, flags, trial_dir, args.settle_seconds
                )
                result.update(
                    pair=pair_index,
                    pair_order="".join(order),
                    slot=slot,
                    label=label,
                )
                pair_trials[condition] = result
                trials.append(result)
            pairs.append(
                {
                    "pair": pair_index,
                    "order": "".join(order),
                    "A": pair_trials["A"],
                    "B": pair_trials["B"],
                }
            )
    finally:
        if args.keep_work:
            print(f"kept work dir: {work_root}", file=sys.stderr)
        else:
            shutil.rmtree(work_root, ignore_errors=True)

    entry_sha_after = sha256_file(entry)
    unchanged = entry_sha_before == entry_sha_after

    summary = {}
    for condition, (label, flags) in conditions.items():
        selected = [trial for trial in trials if trial["condition"] == condition]
        summary[condition] = {
            "label": label,
            "flags": flags,
            "trials": len(selected),
            "confirmation_latency_ms": stats_summary(
                [trial.get("confirmation_latency_ms") for trial in selected]
            ),
            "confirmation_pss_kb": stats_summary(
                [trial.get("at_confirmation", {}).get("pss_kb") for trial in selected]
            ),
            "confirmation_rss_kb": stats_summary(
                [trial.get("at_confirmation", {}).get("rss_kb") for trial in selected]
            ),
            "confirmation_pss_anon_kb": stats_summary(
                [trial.get("at_confirmation", {}).get("pss_anon_kb") for trial in selected]
            ),
            "settled_pss_kb": stats_summary(
                [trial.get("settled_after_2s", {}).get("pss_kb") for trial in selected]
            ),
            "settled_rss_kb": stats_summary(
                [trial.get("settled_after_2s", {}).get("rss_kb") for trial in selected]
            ),
            "settled_pss_anon_kb": stats_summary(
                [trial.get("settled_after_2s", {}).get("pss_anon_kb") for trial in selected]
            ),
            "settled_minus_confirmation_pss_kb": stats_summary(
                [trial.get("settled_minus_confirmation_pss_kb") for trial in selected]
            ),
            "process_count_confirmation": stats_summary(
                [trial.get("at_confirmation", {}).get("process_count") for trial in selected]
            ),
            "process_count_settled": stats_summary(
                [trial.get("settled_after_2s", {}).get("process_count") for trial in selected]
            ),
        }

    paired_deltas = {}
    for metric, getter in (
        (
            "confirmation_pss_kb",
            lambda trial: trial.get("at_confirmation", {}).get("pss_kb"),
        ),
        (
            "settled_pss_kb",
            lambda trial: trial.get("settled_after_2s", {}).get("pss_kb"),
        ),
        (
            "confirmation_rss_kb",
            lambda trial: trial.get("at_confirmation", {}).get("rss_kb"),
        ),
        (
            "settled_rss_kb",
            lambda trial: trial.get("settled_after_2s", {}).get("rss_kb"),
        ),
        (
            "confirmation_pss_anon_kb",
            lambda trial: trial.get("at_confirmation", {}).get("pss_anon_kb"),
        ),
        (
            "settled_pss_anon_kb",
            lambda trial: trial.get("settled_after_2s", {}).get("pss_anon_kb"),
        ),
        (
            "confirmation_latency_ms",
            lambda trial: trial.get("confirmation_latency_ms"),
        ),
    ):
        paired_deltas[metric] = stats_summary(
            [
                (getter(pair["B"]) - getter(pair["A"]))
                if getter(pair["B"]) is not None and getter(pair["A"]) is not None
                else None
                for pair in pairs
            ]
        )

    checks = {
        "flag_supported": support["supported"],
        "entry_unchanged": unchanged,
        "all_confirmation_observed": all(trial.get("confirmation") for trial in trials),
        "all_same_executable": all(trial.get("same_executable") for trial in trials),
        "all_libnode_mapped": all(trial.get("libnode_mapped") for trial in trials),
        "all_no_credentials": all(
            trial.get("no_credential_env_by_construction") for trial in trials
        )
        and all(
            not trial.get("root_environ_has_credentials") for trial in trials
        ),
        "all_fresh_isolated_home": all(
            trial.get("fresh_home_empty_before") for trial in trials
        )
        and all(
            trial.get("root_environ_home_matches_isolated_home", True)
            for trial in trials
        ),
        "all_resize_redrew_prompt": all(
            trial.get("resize_redrew_prompt") for trial in trials
        ),
        "all_double_ctrl_c_clean_exit": all(
            trial.get("interrupts_to_exit") == 2
            and trial.get("clean_exit")
            and trial.get("exit_status") == 0
            and trial.get("signal") is None
            for trial in trials
        ),
        "no_trust_accepted_or_login_attempted": all(
            trial.get("accepted_trust") is False
            and trial.get("login_attempted") is False
            and all(key == "C-c" for key in trial.get("keys_sent", []))
            for trial in trials
        ),
    }
    checks["all_checks_passed"] = all(checks.values())

    report = {
        "schema": "ozma.js_runner.residency.copilot_pty/1",
        "scope": (
            "Paired PTY trust-screen whole-tree memory probe of the real pinned "
            "upstream Copilot 0.0.369 entry on embedded ozma-js; external "
            "real-world workload not owned by this project; isolated offline "
            "disposable homes, no credentials, no login, trust never accepted"
        ),
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "artifacts": {
            "host": str(host),
            "host_sha256": host_sha,
            "entry": str(entry),
            "entry_sha256_before": entry_sha_before,
            "entry_sha256_after": entry_sha_after,
        },
        "flag_support": support,
        "design": {
            "pair_count": args.pairs,
            "trials": len(trials),
            "pair_orders": ["".join(PAIR_ORDERS[(i) % len(PAIR_ORDERS)]) for i in range(args.pairs)],
            "condition_A": "default",
            "condition_B": "--optimize-for-size",
            "settle_seconds": args.settle_seconds,
            "pty_dimensions_initial": [40, 120],
            "pty_dimensions_resize": [32, 100],
            "prompt_pattern": PROMPT.decode("ascii"),
            "tree_memory": "sum of /proc/<pid>/smaps_rollup Pss/Rss over root and recursive descendants",
            "startup_latency": "spawn to 'Confirm with number keys' match",
            "isolated_env": (
                "fresh HOME/TMPDIR/cwd/XDG per trial; offline/auto-update "
                "disabled; closed loopback proxies; explicit env with no "
                "credential variables"
            ),
            "exit_sequence": "resize/redraw prompt then two Ctrl-C interrupts; no acceptance keys",
        },
        "summary": summary,
        "paired_deltas_B_minus_A": paired_deltas,
        "pairs": [
            {
                "pair": pair["pair"],
                "order": pair["order"],
                "A": {
                    "confirmation_latency_ms": pair["A"].get("confirmation_latency_ms"),
                    "confirmation_pss_kb": pair["A"].get("at_confirmation", {}).get("pss_kb"),
                    "settled_pss_kb": pair["A"].get("settled_after_2s", {}).get("pss_kb"),
                    "confirmation_rss_kb": pair["A"].get("at_confirmation", {}).get("rss_kb"),
                    "settled_rss_kb": pair["A"].get("settled_after_2s", {}).get("rss_kb"),
                    "process_count_confirmation": pair["A"].get("at_confirmation", {}).get("process_count"),
                    "process_count_settled": pair["A"].get("settled_after_2s", {}).get("process_count"),
                },
                "B": {
                    "confirmation_latency_ms": pair["B"].get("confirmation_latency_ms"),
                    "confirmation_pss_kb": pair["B"].get("at_confirmation", {}).get("pss_kb"),
                    "settled_pss_kb": pair["B"].get("settled_after_2s", {}).get("pss_kb"),
                    "confirmation_rss_kb": pair["B"].get("at_confirmation", {}).get("rss_kb"),
                    "settled_rss_kb": pair["B"].get("settled_after_2s", {}).get("rss_kb"),
                    "process_count_confirmation": pair["B"].get("at_confirmation", {}).get("process_count"),
                    "process_count_settled": pair["B"].get("settled_after_2s", {}).get("process_count"),
                },
            }
            for pair in pairs
        ],
        "checks": checks,
        "trials": trials,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({
        "output": str(args.output),
        "flag_supported": support["supported"],
        "summary": {
            condition: {
                "confirmation_latency_ms": summary[condition]["confirmation_latency_ms"],
                "confirmation_pss_kb": summary[condition]["confirmation_pss_kb"],
                "settled_pss_kb": summary[condition]["settled_pss_kb"],
                "confirmation_rss_kb": summary[condition]["confirmation_rss_kb"],
                "settled_rss_kb": summary[condition]["settled_rss_kb"],
            }
            for condition in ("A", "B")
        },
        "paired_deltas_B_minus_A": paired_deltas,
        "checks": checks,
    }, indent=2))
    if not checks["all_checks_passed"]:
        raise SystemExit(1)
    return 0


if __name__ == "__main__":
    sys.exit(main())
