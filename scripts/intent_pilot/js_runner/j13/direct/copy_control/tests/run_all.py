#!/usr/bin/env python3
"""Run copy_control build/tests and verify sanitized results; benchmark is single-run."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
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
    output = completed.stdout.replace(str(ROOT), "<copy-control>").replace("/tmp/opencode", "<private-tmp>")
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
    parser.add_argument("--skip-benchmark", action="store_true")
    args = parser.parse_args()
    engine = args.engine.resolve()
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(ROOT / "target")
    env["OZMA_J13_ENGINE"] = str(engine)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    steps = []
    steps.append(run_step("cargo_fmt", ["cargo", "fmt", "--all", "--", "--check"], ROOT, env))
    steps.append(
        run_step(
            "cargo_clippy",
            ["cargo", "clippy", "--workspace", "--all-targets", "--offline", "--", "-D", "warnings"],
            ROOT,
            env,
        )
    )
    steps.append(run_step("cargo_test", ["cargo", "test", "--offline", "--workspace"], ROOT, env))
    steps.append(run_step("build_addon", ["./build.sh"], ROOT, env))
    steps.append(run_step("node_check_lib", ["node", "--check", "lib.cjs"], ROOT, env))
    steps.append(run_step("node_check_scenario", ["node", "--check", "bench/scenario.cjs"], ROOT, env))
    js_tests = [
        ("equivalence", "equivalence.cjs"),
        ("invalid", "invalid.cjs"),
        ("lifetime", "lifetime.cjs"),
        ("workers", "workers.cjs"),
    ]
    for name, script in js_tests:
        steps.append(
            run_step(
                name,
                [str(engine), "--expose-gc", f"tests/{script}", "--out", f"results/{name}.json"],
                ROOT,
                env,
            )
        )
    steps.append(
        run_step("python_fixture", [sys.executable, "tests/test_python_fixture.py"], ROOT, env)
    )
    benchmark_result = ROOT / "results" / "benchmark.json"
    if not args.skip_benchmark:
        steps.append(
            run_step(
                "benchmark",
                [sys.executable, "bench/run_benchmark.py", "--engine", str(engine), "--out", "results/benchmark.json"],
                ROOT,
                env,
            )
        )
    result_files = [
        ROOT / "results" / "equivalence.json",
        ROOT / "results" / "invalid.json",
        ROOT / "results" / "lifetime.json",
        ROOT / "results" / "workers.json",
        ROOT / "results" / "python_fixture.json",
    ]
    if args.skip_benchmark:
        if benchmark_result.is_file():
            result_files.append(benchmark_result)
    else:
        result_files.append(benchmark_result)
    problems = []
    forbidden = ["/tmp/", "/applications/", "ozma-j13-copy-"]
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
        "benchmark_rerun": not args.skip_benchmark,
        "benchmark_result_checked": benchmark_result.is_file(),
        "steps": steps,
        "sanitized_result_files": [path.name for path in result_files],
        "problems": problems,
    }
    out = ROOT / "results" / "run_summary.json"
    temporary = out.with_name(f"{out.name}.tmp-{os.getpid()}")
    temporary.write_text(json.dumps(summary, indent=2) + "\n")
    os.chmod(temporary, 0o600)
    temporary.replace(out)
    print(f"run_all ok={ok} benchmark_rerun={not args.skip_benchmark}")
    if problems:
        print("\n".join(problems))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
