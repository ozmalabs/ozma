#!/usr/bin/env python3
"""Run one validation pair with a clean environment and shared-load monitor.

Does not modify the frozen governor policy or preload defaults. Calls the
existing run_pair.py in the requested sequential order (AB = default then
adaptive, BA = adaptive then default) and preserves all output in a new
directory under results/validation/.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
RUN_PAIR = HERE / "scripts" / "run_pair.py"
VALIDATION_ROOT = HERE / "results" / "validation"


def fixed_env() -> dict[str, str]:
    return {
        "HOME": "/tmp/opencode",
        "TMPDIR": "/tmp/opencode",
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
    }


def count_ozma_js() -> int:
    count = 0
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            target = os.readlink(entry / "exe")
        except OSError:
            continue
        if target.endswith("/ozma-js"):
            count += 1
    return count


def load_snapshot(elapsed_s: float) -> dict:
    load1, load5, load15 = os.getloadavg()
    return {
        "elapsed_s": round(elapsed_s, 3),
        "load1": round(load1, 3),
        "load5": round(load5, 3),
        "load15": round(load15, 3),
        "ozma_js_processes": count_ozma_js(),
    }


def summarize_load(samples: list[dict]) -> dict:
    if not samples:
        return {"samples": 0}
    out = {"samples": len(samples)}
    for key in ("load1", "load5", "load15", "ozma_js_processes"):
        values = [float(item[key]) for item in samples]
        out[f"{key}_min"] = round(min(values), 3)
        out[f"{key}_max"] = round(max(values), 3)
        out[f"{key}_mean"] = round(sum(values) / len(values), 3)
        out[f"{key}_last"] = round(values[-1], 3)
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--name", required=True)
    parser.add_argument("--order", choices=("AB", "BA"), required=True)
    parser.add_argument("--turns", type=int, default=100)
    parser.add_argument("--arm-limit", type=float, default=720.0)
    args = parser.parse_args()

    if not re.fullmatch(r"[A-Za-z0-9_.-]+", args.name):
        raise SystemExit("invalid name")
    output_dir = VALIDATION_ROOT / args.name
    if output_dir.exists():
        raise SystemExit(f"refusing to overwrite existing directory: {output_dir}")
    output_dir.mkdir(parents=True)
    order = "default,adaptive" if args.order == "AB" else "adaptive,default"
    env = fixed_env()
    env_keys = sorted(env)
    samples: list[dict] = []
    stop = threading.Event()
    started = time.monotonic()

    def monitor() -> None:
        while not stop.is_set():
            samples.append(load_snapshot(time.monotonic() - started))
            stop.wait(1.0)

    thread = threading.Thread(target=monitor, daemon=True)
    thread.start()
    cmd = [
        sys.executable,
        str(RUN_PAIR),
        "--output-dir",
        str(output_dir),
        "--turns",
        str(args.turns),
        "--arm-limit",
        str(args.arm_limit),
        "--order",
        order,
    ]
    with (output_dir / "run_pair.stdout.log").open("w", encoding="utf-8") as log:
        proc = subprocess.run(cmd, env=env, stdout=log, stderr=subprocess.STDOUT)
    stop.set()
    thread.join(timeout=2)
    samples.append(load_snapshot(time.monotonic() - started))
    load = {
        "research": "Shared-host load monitor during validation pair",
        "runner_environment_keys": env_keys,
        "runner_environment_clean_fixed": 1,
        "order": args.order,
        "run_pair_exit_code": proc.returncode,
        "wall_seconds": round(time.monotonic() - started, 3),
        "load_summary": summarize_load(samples),
        "load_samples": samples,
        "cpu_count": os.cpu_count() or 0,
    }
    (output_dir / "load.json").write_text(
        json.dumps(load, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(json.dumps(load, indent=2, sort_keys=True))
    return 0 if proc.returncode == 0 else proc.returncode


if __name__ == "__main__":
    raise SystemExit(main())
