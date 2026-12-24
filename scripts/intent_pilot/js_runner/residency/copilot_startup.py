#!/usr/bin/env python3
"""Paired startup-memory probe for the pinned Copilot 0.0.369 --help entry.

The pinned upstream package is an external real-world startup workload, not
synthetic history and not owned by this project. Runs use isolated disposable
homes, offline settings, closed loopback proxies and no credentials.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import statistics
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

from proc_sampler import run_sampled, summarize_samples

ROOT = Path(__file__).resolve().parent
JS_RUNNER = ROOT.parent
DEFAULT_HOST = JS_RUNNER / "host" / "target" / "release" / "ozma-js"
DEFAULT_ENTRY = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js"
)
EXPECTED_ENTRY_SHA256 = (
    "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf"
)
PAIR_ORDERS = [("A", "B"), ("B", "A"), ("A", "B")]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def probe_flag_support(host: Path):
    v8_options = subprocess.run(
        [str(host), "--v8-options"],
        capture_output=True,
        text=True,
        timeout=30,
    )
    listed_lines = [
        line.strip()
        for line in v8_options.stdout.splitlines()
        if "--optimize-for-size" in line
    ]
    script = (
        "console.log(JSON.stringify({"
        "version: process.version,"
        "execArgv: process.execArgv,"
        "v8: process.versions.v8"
        "}))"
    )
    default_probe = subprocess.run(
        [str(host), "-e", script],
        capture_output=True,
        text=True,
        timeout=30,
    )
    flag_probe = subprocess.run(
        [str(host), "--optimize-for-size", "-e", script],
        capture_output=True,
        text=True,
        timeout=30,
    )
    parsed = None
    if flag_probe.returncode == 0:
        try:
            parsed = json.loads(flag_probe.stdout.strip())
        except json.JSONDecodeError:
            parsed = None
    supported = bool(
        v8_options.returncode == 0
        and listed_lines
        and flag_probe.returncode == 0
        and parsed is not None
        and "--optimize-for-size" in parsed.get("execArgv", [])
    )
    return {
        "supported": supported,
        "v8_options_exit_code": v8_options.returncode,
        "v8_options_flag_lines": listed_lines[:2],
        "default_probe": {
            "exit_code": default_probe.returncode,
            "stdout": default_probe.stdout.strip(),
            "stderr": default_probe.stderr.strip(),
        },
        "flag_probe": {
            "exit_code": flag_probe.returncode,
            "stdout": flag_probe.stdout.strip(),
            "stderr": flag_probe.stderr.strip(),
            "parsed": parsed,
        },
    }


def run_once(host: Path, entry: Path, condition: str, flags, work_root: Path):
    directory = work_root / f"run-{len(list(work_root.iterdir())):02d}"
    home = directory / "home"
    tmp = directory / "tmp"
    cwd = directory / "cwd"
    for path in (
        home,
        tmp,
        cwd,
        directory / "xdg-config",
        directory / "xdg-cache",
        directory / "xdg-data",
        directory / "xdg-state",
    ):
        path.mkdir(parents=True, exist_ok=True)
    env = {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "PATH": "/usr/bin:/bin",
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "TZ": "UTC",
        "NO_COLOR": "1",
        "XDG_CONFIG_HOME": str(directory / "xdg-config"),
        "XDG_CACHE_HOME": str(directory / "xdg-cache"),
        "XDG_DATA_HOME": str(directory / "xdg-data"),
        "XDG_STATE_HOME": str(directory / "xdg-state"),
        "COPILOT_AUTO_UPDATE": "false",
        "COPILOT_OFFLINE": "true",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "http_proxy": "http://127.0.0.1:1",
        "https_proxy": "http://127.0.0.1:1",
    }
    command = [str(host), *flags, str(entry), "--help"]
    sampled = run_sampled(command, env=env, cwd=cwd, poll_interval=0.003)
    memory = summarize_samples(sampled["samples"])
    stdout_bytes = sampled["stdout"].encode("utf-8")
    stderr_bytes = sampled["stderr"].encode("utf-8")
    return {
        "condition": condition,
        "flags": flags,
        "command": [str(host), *flags, str(entry), "--help"],
        "exit_code": sampled["returncode"],
        "duration_ms": sampled["duration_ms"],
        "memory_kb": {
            "peak_pss_kb": memory["peak"]["pss_kb"],
            "peak_pss_phase": memory["peak"]["pss_phase"],
            "peak_rss_kb": memory["peak"]["rss_kb"],
            "peak_rss_phase": memory["peak"]["rss_phase"],
            "peak_rss_hwm_kb": memory["peak"]["rss_hwm_kb"],
            "sample_count": memory["sample_count"],
            "samples": memory["by_phase"],
        },
        "stdout_bytes": len(stdout_bytes),
        "stdout_sha256": sha256_bytes(stdout_bytes),
        "stderr_bytes": len(stderr_bytes),
        "stderr_sha256": sha256_bytes(stderr_bytes),
    }


def median_or_none(values):
    values = [value for value in values if value is not None]
    return round(statistics.median(values), 2) if values else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=DEFAULT_HOST)
    parser.add_argument("--entry", type=Path, default=DEFAULT_ENTRY)
    parser.add_argument(
        "--output", type=Path, default=ROOT / "results" / "copilot_startup.json"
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
    work_root = Path(tempfile.mkdtemp(prefix="ozma-copilot-startup-", dir=str(base)))
    conditions = {
        "A": ("default", []),
        "B": ("optimize-for-size", ["--optimize-for-size"]),
    }
    runs = []
    pairs = []
    try:
        for pair_index, order in enumerate(PAIR_ORDERS, start=1):
            pair_runs = []
            for slot, condition in enumerate(order):
                label, flags = conditions[condition]
                print(
                    f"[copilot-startup] pair {pair_index} slot {slot + 1} "
                    f"{condition}={label}",
                    file=sys.stderr,
                    flush=True,
                )
                result = run_once(host, entry, condition, flags, work_root)
                result.update(
                    pair=pair_index,
                    order="".join(order),
                    slot=slot + 1,
                    label=label,
                )
                runs.append(result)
                pair_runs.append(result)
            pair = {"pair": pair_index, "order": "".join(order)}
            for item in pair_runs:
                pair[item["condition"]] = item
            pairs.append(pair)
    finally:
        if args.keep_work:
            print(f"kept work dir: {work_root}", file=sys.stderr)
        else:
            shutil.rmtree(work_root, ignore_errors=True)

    entry_sha_after = sha256_file(entry)
    unchanged = entry_sha_before == entry_sha_after
    by_condition = {
        condition: [run for run in runs if run["condition"] == condition]
        for condition in ("A", "B")
    }
    summary = {}
    for condition, selected in by_condition.items():
        summary[condition] = {
            "label": conditions[condition][0],
            "runs": len(selected),
            "median_peak_pss_kb": median_or_none(
                run["memory_kb"]["peak_pss_kb"] for run in selected
            ),
            "median_peak_rss_kb": median_or_none(
                run["memory_kb"]["peak_rss_kb"] for run in selected
            ),
            "median_cpu_hwm_rss_kb": median_or_none(
                run["memory_kb"]["peak_rss_hwm_kb"] for run in selected
            ),
            "median_duration_ms": median_or_none(
                run["duration_ms"] for run in selected
            ),
            "peak_pss_kb_values": [
                run["memory_kb"]["peak_pss_kb"] for run in selected
            ],
            "peak_rss_kb_values": [
                run["memory_kb"]["peak_rss_kb"] for run in selected
            ],
            "duration_ms_values": [run["duration_ms"] for run in selected],
        }
    paired_deltas = {
        "peak_pss_kb_B_minus_A": [
            pair["B"]["memory_kb"]["peak_pss_kb"]
            - pair["A"]["memory_kb"]["peak_pss_kb"]
            for pair in pairs
        ],
        "peak_rss_kb_B_minus_A": [
            pair["B"]["memory_kb"]["peak_rss_kb"]
            - pair["A"]["memory_kb"]["peak_rss_kb"]
            for pair in pairs
        ],
        "duration_ms_B_minus_A": [
            round(pair["B"]["duration_ms"] - pair["A"]["duration_ms"], 2)
            for pair in pairs
        ],
    }
    stdout_hashes = {run["stdout_sha256"] for run in runs}
    stderr_empty = all(run["stderr_bytes"] == 0 for run in runs)
    exit_all_zero = all(run["exit_code"] == 0 for run in runs)
    parity = {
        "all_stdout_identical": len(stdout_hashes) == 1,
        "stdout_sha256": next(iter(stdout_hashes)) if len(stdout_hashes) == 1 else None,
        "stdout_bytes": runs[0]["stdout_bytes"],
        "all_exit_zero": exit_all_zero,
        "stderr_all_empty": stderr_empty,
        "entry_sha256_before": entry_sha_before,
        "entry_sha256_after": entry_sha_after,
        "entry_unchanged": unchanged,
        "isolated_env_no_credentials": True,
    }
    report = {
        "schema": "ozma.js_runner.residency.copilot_startup/1",
        "scope": (
            "Paired startup memory of the real pinned upstream Copilot 0.0.369 "
            "--help entry on the embedded host; external real-world workload, "
            "not owned by this project, isolated offline home, no credentials"
        ),
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "artifacts": {
            "host": str(host),
            "host_sha256": host_sha,
            "entry": str(entry),
            "entry_sha256_expected": EXPECTED_ENTRY_SHA256,
        },
        "flag_support": support,
        "design": {
            "pair_count": len(PAIR_ORDERS),
            "orders": ["".join(order) for order in PAIR_ORDERS],
            "runs": len(runs),
            "condition_A": "no V8 flag (default)",
            "condition_B": "--optimize-for-size",
            "sampling": "/proc/<pid>/smaps_rollup + /proc/<pid>/status every 3 ms",
        },
        "summary": summary,
        "paired_deltas": {
            **paired_deltas,
            "median_peak_pss_kb_B_minus_A": median_or_none(
                paired_deltas["peak_pss_kb_B_minus_A"]
            ),
            "median_peak_rss_kb_B_minus_A": median_or_none(
                paired_deltas["peak_rss_kb_B_minus_A"]
            ),
            "median_duration_ms_B_minus_A": median_or_none(
                paired_deltas["duration_ms_B_minus_A"]
            ),
        },
        "pairs": [
            {
                "pair": pair["pair"],
                "order": pair["order"],
                "A_peak_pss_kb": pair["A"]["memory_kb"]["peak_pss_kb"],
                "A_peak_rss_kb": pair["A"]["memory_kb"]["peak_rss_kb"],
                "A_duration_ms": pair["A"]["duration_ms"],
                "B_peak_pss_kb": pair["B"]["memory_kb"]["peak_pss_kb"],
                "B_peak_rss_kb": pair["B"]["memory_kb"]["peak_rss_kb"],
                "B_duration_ms": pair["B"]["duration_ms"],
            }
            for pair in pairs
        ],
        "parity": parity,
        "runs": runs,
    }
    ok = (
        parity["all_stdout_identical"]
        and parity["all_exit_zero"]
        and parity["stderr_all_empty"]
        and parity["entry_unchanged"]
        and support["supported"]
    )
    report["checks"] = {
        "flag_supported": support["supported"],
        "parity": ok,
        "all_checks_passed": ok,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({
        "output": str(args.output),
        "flag_supported": support["supported"],
        "summary": summary,
        "paired_deltas": report["paired_deltas"],
        "parity": parity,
        "checks": report["checks"],
    }, indent=2))
    if not ok:
        raise SystemExit(1)
    return 0


if __name__ == "__main__":
    sys.exit(main())
