#!/usr/bin/env python3
"""Run fmt, clippy, Rust tests, build, JS/Python differential tests, and benchmark."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_ENGINE = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")


def run_step(name: str, command: list[str], cwd: Path, env: dict | None = None) -> dict:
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
    output = completed.stdout.replace(str(ROOT), "<direct-dir>")
    output = output.replace("/tmp/opencode", "<private-tmp>")
    if output.strip():
        print(output.rstrip())
    return {
        "name": name,
        "ok": completed.returncode == 0,
        "returncode": completed.returncode,
        "output_tail": "\n".join(output.strip().splitlines()[-12:]),
    }


def check_sanitized(paths: list[Path]) -> list[str]:
    problems: list[str] = []
    forbidden = ["/tmp/", "/applications/", "ozma-j13-direct-bench-"]
    for path in paths:
        if not path.is_file():
            problems.append(f"missing result file {path.name}")
            continue
        text = path.read_text()
        for token in forbidden:
            if token in text:
                problems.append(f"{path.name} contains {token}")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--skip-bench", action="store_true")
    args = parser.parse_args()
    engine = args.engine.resolve()
    results_dir = ROOT / "results"
    results_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["RUST_BACKTRACE"] = "1"
    env["OZMA_J13_ENGINE"] = str(engine)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    steps: list[dict] = []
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
    js_tests = [
        ("equivalence", "equivalence.cjs"),
        ("invalid", "invalid.cjs"),
        ("lifetime", "lifetime.cjs"),
        ("workers", "workers.cjs"),
        ("worker_only", "worker_only.cjs"),
        ("validation", "verify_hashes.cjs"),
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
    if not args.skip_bench:
        steps.append(
            run_step(
                "benchmark",
                [sys.executable, "bench/run_bench.py", "--engine", str(engine), "--out", "results/benchmark.json"],
                ROOT,
                env,
            )
        )
    result_files = [
        results_dir / "equivalence.json",
        results_dir / "invalid.json",
        results_dir / "lifetime.json",
        results_dir / "workers.json",
        results_dir / "worker_only.json",
        results_dir / "validation.json",
        results_dir / "python_fixture.json",
    ]
    if not args.skip_bench:
        result_files.append(results_dir / "benchmark.json")
    problems = check_sanitized(result_files)
    json_ok = True
    for path in result_files:
        if path.is_file():
            try:
                payload = json.loads(path.read_text())
                if not payload.get("ok"):
                    json_ok = False
                    problems.append(f"{path.name} reports ok=false")
            except Exception as error:  # noqa: BLE001
                json_ok = False
                problems.append(f"{path.name} invalid JSON: {error}")
    ok = all(step["ok"] for step in steps) and json_ok and not problems
    summary = {
        "ok": ok,
        "steps": steps,
        "sanitized_result_files": [path.name for path in result_files],
        "problems": problems,
    }
    destination = results_dir / "run_summary.json"
    temporary = destination.with_name(f"{destination.name}.tmp-{os.getpid()}")
    temporary.write_text(json.dumps(summary, indent=2) + "\n")
    os.chmod(temporary, 0o600)
    temporary.replace(destination)
    print(f"run_all ok={ok}")
    if problems:
        print("\n".join(problems))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
