#!/usr/bin/env python3
"""Run async_control self-test, capacity test, main diagnostic, sanitize check."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
CONTROL = HERE.parent
DEFAULT_ENGINE = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")


def run_step(name: str, command: list[str], cwd: Path, env: dict) -> dict:
    print(f"== {name}: {' '.join(command[:3])} ...", flush=True)
    completed = subprocess.run(
        command,
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )
    output = completed.stdout.replace(str(CONTROL), "<async-control>").replace("/tmp/opencode", "<private-tmp>")
    if output.strip():
        print(output.rstrip())
    return {
        "name": name,
        "ok": completed.returncode == 0,
        "returncode": completed.returncode,
        "output_tail": "\n".join(output.strip().splitlines()[-12:]),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", type=Path, default=DEFAULT_ENGINE)
    args = parser.parse_args()
    engine = args.engine.resolve()
    env = os.environ.copy()
    env["OZMA_J13_ENGINE"] = str(engine)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    steps = []
    steps.append(run_step("node_check", ["node", "--check", "lib.cjs"], CONTROL, env))
    steps.append(run_step("node_check_scenario", ["node", "--check", "scenario.cjs"], CONTROL, env))
    steps.append(run_step("self_test", [sys.executable, "tests/test_self.py"], CONTROL, env))
    steps.append(
        run_step(
            "capacity",
            [str(engine), "--expose-gc", "tests/capacity.cjs", "--out", "results/capacity.json"],
            CONTROL,
            env,
        )
    )
    steps.append(
        run_step(
            "diagnostic",
            [sys.executable, "run_diagnostic.py", "--engine", str(engine), "--out", "results/diagnostic.json"],
            CONTROL,
            env,
        )
    )
    result_files = [
        CONTROL / "results" / "self_test.json",
        CONTROL / "results" / "capacity.json",
        CONTROL / "results" / "diagnostic.json",
    ]
    problems = []
    forbidden = ["/tmp/", "/applications/", "ozma-j13-async-"]
    for path in result_files:
        if not path.is_file():
            problems.append(f"missing {path.name}")
            continue
        text = path.read_text()
        for token in forbidden:
            if token in text:
                problems.append(f"{path.name} contains {token}")
        try:
            payload = json.loads(text)
            if not payload.get("ok"):
                problems.append(f"{path.name} reports ok=false")
        except Exception as error:  # noqa: BLE001
            problems.append(f"{path.name} invalid JSON: {error}")
    ok = all(step["ok"] for step in steps) and not problems
    summary = {
        "ok": ok,
        "steps": steps,
        "sanitized_result_files": [path.name for path in result_files],
        "problems": problems,
    }
    out = CONTROL / "results" / "run_summary.json"
    temporary = out.with_name(f"{out.name}.tmp-{os.getpid()}")
    temporary.write_text(json.dumps(summary, indent=2) + "\n")
    os.chmod(temporary, 0o600)
    temporary.replace(out)
    print(f"run_all ok={ok}")
    if problems:
        print("\n".join(problems))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
