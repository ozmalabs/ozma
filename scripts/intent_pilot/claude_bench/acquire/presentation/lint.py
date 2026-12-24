#!/usr/bin/env python3
"""Style/syntax lint for the owned F5/F6 presentation benchmark."""

from __future__ import annotations

import argparse
import ast
import hashlib
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCE_FILES = [
    "workload.mjs",
    "core.mjs",
    "lru.mjs",
    "baseline.mjs",
    "optimized.mjs",
    "reference.mjs",
    "measure.mjs",
    "run.mjs",
    "test.mjs",
    "lint.py",
]


def truncate(text: str, limit: int = 1200) -> str:
    return text if len(text) <= limit else text[:limit] + "\n...[truncated]"


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_command(name: str, command: list[str]) -> dict:
    proc = subprocess.run(
        command,
        cwd=HERE,
        capture_output=True,
        text=True,
        check=False,
        timeout=120,
    )
    return {
        "name": name,
        "command": " ".join(command),
        "ok": proc.returncode == 0,
        "stdout": truncate(proc.stdout),
        "stderr": truncate(proc.stderr),
    }


def validate_report(report_path: Path) -> list[dict]:
    checks: list[dict] = []

    def add(name: str, condition: bool, detail=None) -> None:
        checks.append({"name": name, "ok": bool(condition), "detail": detail})

    if not report_path.is_file():
        add("report_exists", False, str(report_path))
        return checks
    try:
        report = json.loads(report_path.read_text())
    except Exception as exc:  # noqa: BLE001 - report may be malformed
        add("report_json_valid", False, str(exc))
        return checks
    add("report_schema", report.get("schema") == "ozma.claude_bench.acquire.presentation.report/1",
        report.get("schema"))
    workload = report.get("workload", {})
    add("report_workload_650x1000",
        workload.get("deterministic_turns") == 650 and workload.get("lines_per_turn") == 1000,
        {"turns": workload.get("deterministic_turns"), "lines": workload.get("lines_per_turn")})
    points = workload.get("checkpoint_turns", [])
    expected_points = list(range(0, 601, 100)) + [650]
    add("report_checkpoints_0_to_650",
        points == expected_points,
        points)
    assertions = report.get("assertions", [])
    add("report_assertions_nonempty", len(assertions) >= 15, len(assertions))
    failed = [item["name"] for item in assertions if not item.get("ok")]
    add("report_assertions_all_ok", not failed, failed)
    parity = report.get("parity", {})
    add("report_parity_all_equal",
        parity.get("all_growth_equal") is True
        and parity.get("all_sweep_equal") is True
        and parity.get("reference_verified") is True
        and not parity.get("mismatches"),
        {"growth": parity.get("all_growth_equal"), "sweep": parity.get("all_sweep_equal")})
    tests = report.get("tests", {})
    add("report_tests_ok",
        tests.get("node", {}).get("failed") == 0
        and tests.get("bun", {}).get("failed") == 0
        and tests.get("node", {}).get("passed", 0) > 0
        and tests.get("bun", {}).get("passed", 0) > 0,
        {key: {"passed": value.get("passed"), "failed": value.get("failed")}
         for key, value in tests.items()})
    bounds = report.get("cache_bounds", {})
    bounds_ok = True
    for runtime in ("node", "bun"):
        item = bounds.get(runtime, {})
        if not item.get("caches"):
            bounds_ok = False
            continue
        if item.get("finalTotalBytes", 1) > item.get("maxCacheBytes", 0):
            bounds_ok = False
        if item.get("peakTotalBytes", 1) > item.get("maxCacheBytes", 0):
            bounds_ok = False
        for cache in item["caches"].values():
            if cache["bytes"] > cache["maxBytes"] or cache["peakBytes"] > cache["maxBytes"]:
                bounds_ok = False
    add("report_cache_bounds_ok", bounds_ok, list(bounds))
    runs = report.get("runs", {})
    growth_ok = True
    for runtime in ("node", "bun"):
        for host in ("baseline", "optimized"):
            run = runs.get(runtime, {}).get(host, {})
            records = run.get("growth", [])
            expected_turns = list(range(0, 601, 100)) + [650]
            if [record.get("turns") for record in records] != expected_turns:
                growth_ok = False
            if not all(record.get("reference_match") is True for record in records):
                growth_ok = False
    add("report_runs_growth_ok", growth_ok)
    memory_ok = True
    for runtime in ("node", "bun"):
        base = runs.get(runtime, {}).get("baseline", {}).get("final", {}).get("memory", {})
        opt = runs.get(runtime, {}).get("optimized", {}).get("final", {}).get("memory", {})
        if not (opt.get("pss_kib", 1) < base.get("pss_kib", 0)):
            memory_ok = False
        if not (opt.get("heap_used_bytes", 1) < base.get("heap_used_bytes", 0)):
            memory_ok = False
    add("report_optimized_memory_lower", memory_ok)
    recorded = report.get("environment", {}).get("source_files", {})
    source_ok = True
    for name in SOURCE_FILES:
        path = HERE / name
        if not path.is_file() or recorded.get(name) != sha256_file(path):
            source_ok = False
    add("report_source_digests_match", source_ok)
    return checks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()

    checks: list[dict] = []
    for name in SOURCE_FILES:
        path = HERE / name
        if not path.is_file():
            checks.append({"name": f"exists:{name}", "ok": False, "detail": str(path)})
            continue
        checks.append({"name": f"exists:{name}", "ok": True})
        text = path.read_text()
        lines = text.splitlines()
        if name.endswith((".mjs", ".cjs")):
            checks.append(run_command(f"node_check:{name}", ["node", "--check", name]))
            chevrons = 0
            for lineno, line in enumerate(lines, start=1):
                if "\t" in line:
                    chevrons += 1
                if line.rstrip() != line:
                    chevrons += 1
                if len(line) > 120:
                    chevrons += 1
            checks.append({
                "name": f"style:{name}",
                "ok": chevrons == 0 and "TODO" not in text and "FIXME" not in text
                and "eval(" not in text,
                "detail": {"violations": chevrons, "lines": len(lines)},
            })
            checks.append({
                "name": f"newline:{name}",
                "ok": text.endswith("\n") and not text.endswith("\n\n"),
            })
        elif name.endswith(".py"):
            try:
                ast.parse(text)
                parsed = True
            except SyntaxError:
                parsed = False
            checks.append({"name": f"python_ast:{name}", "ok": parsed})
            style_bad = any(
                "\t" in line or line.rstrip() != line or len(line) > 120
                for line in lines
            )
            marker_bad = name != "lint.py" and (
                "TODO" in text or "FIXME" in text
            )
            checks.append({
                "name": f"style:{name}",
                "ok": not style_bad and not marker_bad,
            })
            checks.append({"name": f"newline:{name}", "ok": text.endswith("\n")})

    if args.report:
        checks.extend(validate_report(args.report))

    ok = all(item["ok"] for item in checks)
    result = {
        "schema": "ozma.claude_bench.acquire.presentation.lint/1",
        "ok": ok,
        "checks": checks,
        "failed": [item["name"] for item in checks if not item["ok"]],
    }
    if args.output:
        args.output.write_text(json.dumps(result, indent=2) + "\n")
    print(f"lint: {len(checks)} checks, {'ok' if ok else 'FAILED'}")
    if not ok:
        for item in checks:
            if not item["ok"]:
                print(f"FAIL {item['name']}: {truncate(str(item.get('detail') or item.get('stderr') or ''), 500)}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
