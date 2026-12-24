#!/usr/bin/env python3
"""Static checks, host self-tests, tests and report invariants for attribution."""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE
sys.path.insert(0, str(ROOT))

import run

BUN = run.DEFAULT_BUN
NODE = shutil.which("node")
REQUIRED_FILES = [
    "host.mjs",
    "run.py",
    "lint.py",
    "README.md",
    "report.json",
    "tests/test_attribution.py",
]


def truncate(text: str, limit: int = 2000) -> str:
    return text if len(text) <= limit else text[:limit] + "\n...[truncated]"


def run_command(name: str, command: list[str], timeout: float = 180.0) -> dict:
    proc = subprocess.run(
        command,
        cwd=HERE,
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
    )
    return {
        "name": name,
        "command": " ".join(str(part) for part in command),
        "ok": proc.returncode == 0,
        "returncode": proc.returncode,
        "stdout": truncate(proc.stdout),
        "stderr": truncate(proc.stderr),
    }


def main() -> None:
    checks: list[dict] = []

    def check(name: str, condition: bool, detail=None) -> None:
        checks.append({"name": name, "ok": bool(condition), "detail": detail})

    for filename in REQUIRED_FILES:
        path = HERE / filename
        check(f"file_{filename.replace('/', '_')}", path.is_file(), str(path))

    for filename in ("run.py", "lint.py", "tests/test_attribution.py"):
        path = HERE / filename
        try:
            compile(path.read_text(), str(path), "exec")
            ok = True
            detail = None
        except (OSError, SyntaxError, ValueError) as error:  # pragma: no cover - diagnostic path
            ok = False
            detail = str(error)
        check(f"python_syntax_{filename.replace('/', '_')}", ok, detail)

    host_text = (HERE / "host.mjs").read_text()
    forbidden = {
        "no_math_random": "Math.random" not in host_text,
        "no_network": not re.search(r"https?://|node:http|node:net|fetch\s*\(", host_text),
        "no_child_process": "child_process" not in host_text,
        "no_date_now": "Date.now" not in host_text,
        "honest_host_comment": (
            "not Claude Code, GitHub Copilot" in host_text
        ),
    }
    for name, condition in forbidden.items():
        check(f"host_static_{name}", condition)

    node_check = run_command("node_check", [str(NODE), "--check", str(HERE / "host.mjs")])
    check("host_node_syntax", node_check["ok"], node_check["stderr"])

    for runtime, binary in (("node", Path(NODE) if NODE else None), ("bun", BUN)):
        if binary is None or not binary.is_file():
            check(f"self_test_{runtime}", False, f"binary missing: {binary}")
            continue
        result = run_command(
            f"self_test_{runtime}",
            [str(binary), "--expose-gc", str(HERE / "host.mjs"), "--mode", "self-test"],
        )
        detail = result["stderr"]
        count = 0
        if result["ok"]:
            try:
                parsed = json.loads(result["stdout"])
                count = parsed["checks"]
                ok = parsed.get("ok") is True and count >= 40
                detail = {"checks": count, "runtime": parsed["runtime"]["runtime"]}
            except (ValueError, KeyError, TypeError) as error:
                ok = False
                detail = f"invalid self-test JSON: {error}"
        else:
            ok = False
        check(f"self_test_{runtime}", ok, detail)

    report_path = HERE / "report.json"
    if not report_path.is_file():
        check("report_present", False, "report.json missing")
    else:
        report = json.loads(report_path.read_text())
        params = report["params"]
        reference = run.reference_workload(
            params["turns"],
            params["lines"],
            run.checkpoint_turns(params["turns"], params["checkpoint_every"]),
        )
        check("report_schema", report.get("schema") == run.SCHEMA, report.get("schema"))
        check(
            "report_scope_not_installed_cli",
            "not installed Claude Code or GitHub Copilot"
            in report["scope"]["kind"],
            report["scope"]["kind"],
        )
        env = report["environment"]
        check(
            "report_node_20",
            env["node"]["version"].startswith("v20."),
            env["node"]["version"],
        )
        check("report_bun_1_5_0", env["bun"]["version"] == "1.5.0", env["bun"]["version"])
        check(
            "report_flags_expose_gc",
            env["host_flags"] == ["--expose-gc"],
            env["host_flags"],
        )
        for runtime in ("node", "bun"):
            for field in ("binary", "version", "sha256"):
                value = env[runtime].get(field)
                if field == "sha256":
                    ok = isinstance(value, str) and len(value) == 64
                else:
                    ok = isinstance(value, str) and bool(value)
                check(f"report_env_{runtime}_{field}", ok, value)
        check(
            "report_params",
            params["turns"] == 650
            and params["lines"] == 1000
            and params["width"] == 120
            and params["viewport"] == 40
            and params["checkpoint_turns"]
            == [0, 100, 200, 300, 400, 500, 600, 650],
            params,
        )
        check(
            "report_reference_digest",
            reference["transcript_digest"] == report["reference"]["transcript_digest"]
            and reference["transcript_bytes"] == report["reference"]["transcript_bytes"]
            and reference["totals"] == report["reference"]["totals"],
            {
                "digest": reference["transcript_digest"],
                "bytes": reference["transcript_bytes"],
            },
        )
        parity = report["retention"]["parity"]
        parity_keys = [
            "all_runtimes_and_cases_present",
            "all_transcript_digests_equal",
            "all_transcript_bytes_equal",
            "matches_python_reference_digest",
            "matches_python_reference_bytes",
            "all_counts_match_reference",
            "complete_turn_chain",
            "all_final_viewport_digests_equal",
            "all_each_turn_verified",
            "all_full_cases_reconstruct_from_retained_state",
            "viewport_bounded_every_checkpoint",
        ]
        check(
            "report_retention_parity",
            all(parity.get(key) is True for key in parity_keys),
            {key: parity.get(key) for key in parity_keys},
        )
        check(
            "report_turn_verifications",
            parity.get("total_turn_verifications") == 10 * 651,
            parity.get("total_turn_verifications"),
        )
        cases = report["retention"]["cases"]
        raw_samples = 0
        raw_ok = True
        for runtime in ("node", "bun"):
            for case in run.CASES:
                item = cases[runtime][case]
                samples = item["samples"]
                raw_samples += len(samples)
                if item["turns_verified"] != 651 or not all(item["checks"].values()):
                    raw_ok = False
                if item["transcript_digest"] != reference["transcript_digest"]:
                    raw_ok = False
                for sample in samples:
                    memory = sample["memory"]
                    if not (
                        isinstance(memory.get("heap_used_bytes"), int)
                        and isinstance(memory.get("rss_bytes"), int)
                        and isinstance(memory.get("smaps_rollup", {}).get("pss_kib"), int)
                        and "raw_kib" in memory.get("smaps_rollup", {})
                    ):
                        raw_ok = False
                    if case == "viewport_only" and sample["retained"]["ring_rows"] > 40:
                        raw_ok = False
        check(
            "report_raw_samples_complete",
            raw_ok and raw_samples == 80,
            {"sample_count": raw_samples},
        )
        allocation = report["allocation"]
        cells = allocation["cells"]
        check(
            "report_allocation_cells",
            len(cells) == 24
            and all(cell["verified"] for cell in cells)
            and allocation["parity"]["all_cells_verified"] is True
            and allocation["parity"]["payload_digest_matches_across_reps_and_runtimes"] is True
            and all(cell["retained_amplification"] > 0 for cell in cells),
            {"cells": len(cells)},
        )
        check(
            "report_raw_index",
            report["raw_samples_index"]["retention_checkpoint_count"] == 80
            and report["raw_samples_index"]["allocation_cell_count"] == 24,
            report["raw_samples_index"],
        )

    readme_path = HERE / "README.md"
    if readme_path.is_file():
        readme = " ".join(readme_path.read_text().split())
        for needle in (
            "F1/F7",
            "Node 20",
            "Bun 1.5.0",
            "not installed Claude Code or GitHub Copilot",
            "report.json",
            "run.py",
            "tests/test_attribution.py",
            "lint.py",
        ):
            check(f"readme_contains_{needle.replace(' ', '_').replace('/', '_')}", needle in readme)

    unittest_result = run_command(
        "unit_tests",
        [sys.executable, "-m", "unittest", "discover", "-s", "tests", "-v"],
        timeout=240.0,
    )
    check("unit_tests", unittest_result["ok"], unittest_result["stderr"][-1500:] or unittest_result["stdout"][-1500:])

    failed = [item for item in checks if not item["ok"]]
    for item in checks:
        print(f"[{'ok' if item['ok'] else 'FAIL'}] {item['name']}")
    print(f"lint: {len(checks) - len(failed)}/{len(checks)} checks passed")
    if failed:
        print(json.dumps(failed, indent=2))
        sys.exit(1)


if __name__ == "__main__":
    main()
