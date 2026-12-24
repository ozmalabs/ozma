#!/usr/bin/python3
"""Run matched stock/policy Copilot PTY trials via the sibling terminal.py.

terminal.py builds a fresh child environment, so the policy arm uses
policy-wrapper.sh to add the explicit disposable opt-in marker before the
Rust launcher replaces itself with the pinned unmodified executable. Raw
terminal.py JSON is reduced here to compact, sanitized summaries.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
DEFAULT_TERMINAL = HERE.parent / "claude_bench" / "acquire" / "terminal.py"
DEFAULT_STOCK = Path(
    "/tmp/opencode/e-copilot/node_modules/@github/copilot-linux-x64/copilot"
)
DEFAULT_LAUNCHER = HERE / "launcher" / "target" / "release" / "copilot-preview"
DEFAULT_WRAPPER = HERE / "policy-wrapper.sh"
DEFAULT_OUTPUT = HERE / "results" / "report.json"

EXPECTED_VERSION = "1.0.129"
EXPECTED_SHA256 = "d1eadd609a339dfd7131a677b375885dee1eeedf27fffe93c06a40d1db0a5bb3"
POLICY_ENV = "COPILOT_PREVIEW_ALLOCATOR_POLICY"
POLICY_VALUE = "disposable"
POLICY_MALLOC = {"MALLOC_ARENA_MAX": "2", "MALLOC_TRIM_THRESHOLD_": "131072"}
MEMORY_KEYS = ("Pss", "Pss_Anon", "Pss_File", "Rss")
DEFAULT_TURNS = 40
DEFAULT_LINES = 1000
DEFAULT_SETTLE = 0.12
DEFAULT_TERMINAL_SIZE = [40, 120]
DEFAULT_TIMEOUT = 900.0


def sha256_file(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def atomic_json(path: Path, payload: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(payload, indent=2, sort_keys=True, allow_nan=False) + "\n"
    temporary = path.with_name(f".{path.name}.partial.{os.getpid()}")
    temporary.write_text(text, encoding="utf-8")
    os.replace(temporary, path)


def check_binary_identity(stock: Path) -> str:
    if not stock.is_file():
        raise RuntimeError(f"missing pinned Copilot executable: {stock}")
    digest = sha256_file(stock)
    if digest != EXPECTED_SHA256:
        raise RuntimeError(
            f"pinned Copilot executable drift: {digest} != {EXPECTED_SHA256}"
        )
    return digest


def check_version(executable: Path) -> str:
    with tempfile.TemporaryDirectory(prefix="copilot-preview-version-") as home:
        env = {
            "HOME": home,
            "TMPDIR": home,
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
        }
        proc = subprocess.run(
            [str(executable), "--version"],
            env=env,
            text=True,
            capture_output=True,
            timeout=30,
            check=False,
        )
    output = (proc.stdout + proc.stderr).strip()
    if proc.returncode != 0 or EXPECTED_VERSION not in output:
        raise RuntimeError(
            f"unexpected version from {executable}: exit={proc.returncode} {output[:300]}"
        )
    return EXPECTED_VERSION


def validate_raw(
    raw: dict[str, Any],
    *,
    turns: int,
    lines: int,
    settle: float,
) -> list[dict[str, Any]]:
    if raw.get("host") != "copilot":
        raise ValueError("unexpected host")
    if raw.get("lines") != lines or raw.get("settle") != settle:
        raise ValueError("terminal protocol mismatch")
    if raw.get("terminal") != DEFAULT_TERMINAL_SIZE:
        raise ValueError("terminal dimensions mismatch")
    rows = raw.get("rows")
    if not isinstance(rows, list) or len(rows) != turns + 1:
        raise ValueError("response row count mismatch")
    for index, row in enumerate(rows):
        if row.get("turn") != index:
            raise ValueError(f"turn sequence mismatch at {index}")
        if not isinstance(row.get("markers"), int) or row["markers"] < 1:
            raise ValueError(f"invalid request marker count at {index}")
        if not isinstance(row.get("response_bytes"), int) or row["response_bytes"] < 1:
            raise ValueError(f"invalid response size at {index}")
        if not isinstance(row.get("processes"), int) or row["processes"] < 1:
            raise ValueError(f"invalid process count at {index}")
        for key in MEMORY_KEYS:
            if not isinstance(row.get(key), int) or row[key] < 0:
                raise ValueError(f"invalid {key} at {index}")
    idle = raw.get("idle_10s")
    if not isinstance(idle, dict) or idle.get("processes", 0) < 1:
        raise ValueError("missing idle sample")
    for key in MEMORY_KEYS:
        if not isinstance(idle.get(key), int) or idle[key] < 0:
            raise ValueError(f"invalid idle {key}")
    return rows


def compact_trial(
    raw: dict[str, Any],
    *,
    pair: int,
    order: str,
    arm: str,
    wall_s: float,
    raw_sha256: str,
    turns: int,
    lines: int,
    settle: float,
) -> dict[str, Any]:
    rows = validate_raw(raw, turns=turns, lines=lines, settle=settle)
    peak = {key: max(row[key] for row in rows) for key in MEMORY_KEYS}
    peak_turn = {
        key: max(rows, key=lambda row: row[key])["turn"] for key in MEMORY_KEYS
    }
    idle = raw["idle_10s"]
    return {
        "pair": pair,
        "order": order,
        "arm": arm,
        "wall_s": round(wall_s, 3),
        "rows": len(rows),
        "turns_arg": turns,
        "end_markers_expected": turns + 1,
        "end_markers_matched": len(rows),
        "marker_counts": [row["markers"] for row in rows],
        "response_bytes": [row["response_bytes"] for row in rows],
        "processes_max": max(row["processes"] for row in rows),
        "peak": peak,
        "peak_turn": peak_turn,
        "final_turn": {key: rows[-1][key] for key in MEMORY_KEYS},
        "idle_10s": {key: idle[key] for key in MEMORY_KEYS},
        "idle_processes": idle["processes"],
        "raw_sha256": raw_sha256,
    }


def _diff(candidate: dict[str, int | float], control: dict[str, int | float]) -> dict[str, Any]:
    delta_ms = candidate - control
    return {
        "stock": control,
        "policy": candidate,
        "delta": delta_ms,
        "pct": round(100 * delta_ms / control, 2) if control else None,
    }


def analyze_trials(
    trials: list[dict[str, Any]], *, allow_incomplete: bool = False
) -> dict[str, Any]:
    if not trials:
        raise ValueError("no trials")
    baseline_markers = trials[0]["marker_counts"]
    baseline_sizes = trials[0]["response_bytes"]
    for trial in trials:
        if trial["marker_counts"] != baseline_markers:
            raise ValueError(
                f"request marker continuity drift in {trial['pair']}/{trial['arm']}"
            )
        if trial["response_bytes"] != baseline_sizes:
            raise ValueError(
                f"response size drift in {trial['pair']}/{trial['arm']}"
            )
    by_pair: dict[int, dict[str, dict[str, Any]]] = {}
    for trial in trials:
        by_pair.setdefault(trial["pair"], {})[trial["arm"]] = trial
    pairs = []
    for pair_id in sorted(by_pair):
        arms = by_pair[pair_id]
        if set(arms) != {"stock", "policy"}:
            if allow_incomplete:
                continue
            raise ValueError(f"incomplete pair {pair_id}")
        stock = arms["stock"]
        policy = arms["policy"]
        pairs.append(
            {
                "pair": pair_id,
                "order": stock["order"],
                "marker_counts_equal": stock["marker_counts"] == policy["marker_counts"],
                "response_sizes_equal": stock["response_bytes"]
                == policy["response_bytes"],
                "wall_s": _diff(policy["wall_s"], stock["wall_s"]),
                "peak": {
                    key: _diff(policy["peak"][key], stock["peak"][key])
                    for key in MEMORY_KEYS
                },
                "idle_10s": {
                    key: _diff(policy["idle_10s"][key], stock["idle_10s"][key])
                    for key in MEMORY_KEYS
                },
            }
        )
    medians: dict[str, dict[str, Any] | None] = {}
    for arm in ("stock", "policy"):
        selected = [trial for trial in trials if trial["arm"] == arm]
        if not selected:
            medians[arm] = None
            continue
        medians[arm] = {
            "wall_s": round(statistics.median(t["wall_s"] for t in selected), 3),
            "peak": {
                key: int(statistics.median(t["peak"][key] for t in selected))
                for key in MEMORY_KEYS
            },
            "idle_10s": {
                key: int(statistics.median(t["idle_10s"][key] for t in selected))
                for key in MEMORY_KEYS
            },
        }
    return {
        "continuity": {
            "all_end_markers_matched": all(
                trial["end_markers_matched"] == trial["end_markers_expected"]
                for trial in trials
            ),
            "end_markers_per_trial": trials[0]["end_markers_expected"],
            "first_end_marker": "ENDREPLY0000",
            "last_end_marker": f"ENDREPLY{trials[0]['turns_arg']:04d}",
            "request_marker_counts_equal_across_all_trials": True,
            "response_sizes_equal_across_all_trials": True,
            "request_marker_counts": baseline_markers,
        },
        "pairs": pairs,
        "medians": medians,
    }


def _run_terminal(
    *,
    terminal: Path,
    executable: Path,
    turns: int,
    lines: int,
    settle: float,
    raw_path: Path,
    timeout: float,
) -> float:
    command = [
        sys.executable,
        str(terminal),
        "--copilot",
        str(executable),
        "--turns",
        str(turns),
        "--lines",
        str(lines),
        "--settle",
        str(settle),
        "--output",
        str(raw_path),
    ]
    env = os.environ.copy()
    env.pop(POLICY_ENV, None)
    for key in POLICY_MALLOC:
        env.pop(key, None)
    if Path("/tmp/opencode").is_dir():
        env["TMPDIR"] = "/tmp/opencode"
    started = time.perf_counter()
    proc = subprocess.run(
        command,
        env=env,
        text=True,
        capture_output=True,
        timeout=timeout,
        check=False,
    )
    wall_s = time.perf_counter() - started
    if proc.returncode != 0:
        raise RuntimeError(
            f"terminal.py failed for {executable.name}: exit={proc.returncode}\n"
            f"stdout:\n{proc.stdout[-1200:]}\nstderr:\n{proc.stderr[-2500:]}"
        )
    if not raw_path.is_file():
        raise RuntimeError("terminal.py exited without output JSON")
    return wall_s


def run_experiment(args: argparse.Namespace) -> dict[str, Any]:
    stock = args.stock.resolve()
    terminal = args.terminal.resolve()
    wrapper = args.wrapper.resolve()
    launcher = args.launcher.resolve()
    for required in (terminal, wrapper, launcher):
        if not required.is_file():
            raise RuntimeError(f"missing required file: {required}")
    binary_sha = check_binary_identity(stock)
    check_version(stock)
    check_version(launcher)
    if check_binary_identity(stock) != binary_sha:
        raise RuntimeError("pinned Copilot executable changed during version check")
    launcher_sha = sha256_file(launcher)
    report: dict[str, Any] = {
        "spec": "internal/specs/copilot-transparent-preview.md",
        "scope": "disposable local PTY feasibility only; no production benefit claim",
        "generated_at": dt.datetime.now(dt.timezone.utc).isoformat(
            timespec="seconds"
        ),
        "host": "copilot",
        "version": EXPECTED_VERSION,
        "binary_sha256": binary_sha,
        "launcher_sha256": launcher_sha,
        "policy": {
            "opt_in_env": POLICY_ENV,
            "opt_in_value": POLICY_VALUE,
            "env": POLICY_MALLOC,
            "installed_config_changed": False,
        },
        "protocol": {
            "terminal_script": "../claude_bench/acquire/terminal.py",
            "turns": args.turns,
            "rows_expected": args.turns + 1,
            "lines": args.lines,
            "settle": args.settle,
            "terminal": DEFAULT_TERMINAL_SIZE,
            "pairs": [
                {"pair": 1, "order": "AB"},
                {"pair": 2, "order": "BA"},
            ],
            "arm_a": "stock",
            "arm_b": "launcher policy",
            "wall_includes": "terminal.py startup, prompts, final quiet wait and write",
        },
        "trials": [],
    }
    trial_plan = [
        (1, "AB", "stock"),
        (1, "AB", "policy"),
        (2, "BA", "policy"),
        (2, "BA", "stock"),
    ]
    with tempfile.TemporaryDirectory(prefix="copilot-preview-runs-") as temp:
        temp_root = Path(temp)
        for pair, order, arm in trial_plan:
            executable = stock if arm == "stock" else wrapper
            raw_path = temp_root / f"pair{pair}-{arm}.json"
            print(f"running pair {pair} ({order}) arm {arm} ...", flush=True)
            wall_s = _run_terminal(
                terminal=terminal,
                executable=executable,
                turns=args.turns,
                lines=args.lines,
                settle=args.settle,
                raw_path=raw_path,
                timeout=args.timeout,
            )
            raw_bytes = raw_path.read_bytes()
            raw = json.loads(raw_bytes)
            trial = compact_trial(
                raw,
                pair=pair,
                order=order,
                arm=arm,
                wall_s=wall_s,
                raw_sha256=hashlib.sha256(raw_bytes).hexdigest(),
                turns=args.turns,
                lines=args.lines,
                settle=args.settle,
            )
            report["trials"].append(trial)
            print(
                f"  wall={trial['wall_s']}s peak PSS={trial['peak']['Pss']} "
                f"peak RSS={trial['peak']['Rss']} idle PSS={trial['idle_10s']['Pss']} "
                f"idle RSS={trial['idle_10s']['Rss']}",
                flush=True,
            )
            partial = dict(report)
            partial["analysis"] = analyze_trials(
                report["trials"], allow_incomplete=True
            )
            atomic_json(args.output.with_suffix(".partial.json"), partial)
    report["analysis"] = analyze_trials(report["trials"])
    if check_binary_identity(stock) != binary_sha:
        raise RuntimeError("pinned Copilot executable changed during run")
    atomic_json(args.output, report)
    args.output.with_suffix(".partial.json").unlink(missing_ok=True)
    return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--terminal", type=Path, default=DEFAULT_TERMINAL)
    parser.add_argument("--stock", type=Path, default=DEFAULT_STOCK)
    parser.add_argument("--launcher", type=Path, default=DEFAULT_LAUNCHER)
    parser.add_argument("--wrapper", type=Path, default=DEFAULT_WRAPPER)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--turns", type=int, default=DEFAULT_TURNS)
    parser.add_argument("--lines", type=int, default=DEFAULT_LINES)
    parser.add_argument("--settle", type=float, default=DEFAULT_SETTLE)
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT)
    args = parser.parse_args()
    report = run_experiment(args)
    print(json.dumps(report["analysis"], indent=2), flush=True)


if __name__ == "__main__":
    main()
