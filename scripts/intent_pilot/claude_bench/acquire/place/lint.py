#!/usr/bin/env python3
"""Run offline Rust/Python checks and verify trial evidence for pack-place."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
TARGET = Path("/tmp/opencode/pack-place-lint-target")
RELEASE_BINARY = TARGET / "release" / "pack-place"
EVIDENCE = HERE / "evidence" / "lint.json"


def run(name: str, command: list[str], env: dict[str, str]) -> dict:
    proc = subprocess.run(
        command,
        cwd=HERE,
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=300,
    )
    return {
        "name": name,
        "command": " ".join(command),
        "returncode": proc.returncode,
        "ok": proc.returncode == 0,
        "stdout": proc.stdout[-4000:],
        "stderr": proc.stderr[-4000:],
    }


def main() -> int:
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(TARGET)
    env["PYTHONPYCACHEPREFIX"] = "/tmp/opencode/pack-place-pycache"
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    checks = [
        run("cargo_fmt", ["cargo", "fmt", "--check"], env),
        run(
            "cargo_clippy",
            ["cargo", "clippy", "--offline", "--locked", "--all-targets", "--", "-D", "warnings"],
            env,
        ),
        run("cargo_test", ["cargo", "test", "--offline", "--locked"], env),
        run(
            "cargo_build_release",
            ["cargo", "build", "--offline", "--locked", "--release"],
            env,
        ),
        run("python_compile", [sys.executable, "-m", "py_compile", "run_trials.py", "lint.py"], env),
        run(
            "trial_evidence_check",
            [
                sys.executable,
                "run_trials.py",
                "--binary",
                str(RELEASE_BINARY),
                "--check",
            ],
            env,
        ),
    ]
    result = {
        "schema": "ozma.claude_bench.acquire.place.lint/1",
        "created_at": datetime.now(UTC).isoformat(),
        "all_ok": all(item["ok"] for item in checks),
        "checks": checks,
    }
    EVIDENCE.write_text(json.dumps(result, indent=2) + "\n")
    for item in checks:
        print(f"{item['name']}: {'ok' if item['ok'] else 'FAILED'}")
        if not item["ok"]:
            if item["stdout"]:
                print(item["stdout"])
            if item["stderr"]:
                print(item["stderr"], file=sys.stderr)
    return 0 if result["all_ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
