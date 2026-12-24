#!/usr/bin/env python3
"""Build trials from the actual D-series evidence and run pack-place.

Each workload is kept in a separate input and result file. No file outside this
directory is modified.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
BENCH = HERE.parent.parent
INPUTS = HERE / "trials" / "inputs"
RESULTS = HERE / "trials" / "results"
EVIDENCE = HERE / "evidence" / "trials.json"
SOURCES = {
    "paired-bundle-full": BENCH / "paired-bundle-full.json",
    "paired-wasm-full": BENCH / "paired-wasm-full.json",
    "resident-report": BENCH / "resident" / "evidence" / "report.json",
}


def load(name: str):
    return json.loads(SOURCES[name].read_text())


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def suite_trials():
    bundle = load("paired-bundle-full")
    base_wall = [pair["base"]["wall_s"] * 1000.0 for pair in bundle["pairs"]]
    bundle_wall = [pair["bundle"]["wall_s"] * 1000.0 for pair in bundle["pairs"]]
    yield {
        "id": "paired-bundle-full",
        "workload": "claude-mod-full-suite",
        "mode": "fresh-cli-session",
        "source": "paired-bundle-full.json",
        "expected_selected": "bundle",
        "input": {
            "sessions": 1,
            "candidates": [
                {
                    "name": "original",
                    "qualified": True,
                    "wall_ms": base_wall,
                    "acquire_ms": 0.0,
                    "bridge_ms": 0.0,
                },
                {
                    "name": "bundle",
                    "qualified": True,
                    "wall_ms": bundle_wall,
                    "acquire_ms": bundle["transform_ms"],
                    "bridge_ms": 0.0,
                },
            ],
        },
    }

    wasm = load("paired-wasm-full")
    bundle_wall = [pair["bundle"]["wall_s"] * 1000.0 for pair in wasm["pairs"]]
    wasm_wall = [pair["wasm"]["wall_s"] * 1000.0 for pair in wasm["pairs"]]
    yield {
        "id": "paired-wasm-full",
        "workload": "claude-mod-full-suite",
        "mode": "fresh-cli-session",
        "source": "paired-wasm-full.json",
        "expected_selected": "original",
        "input": {
            "sessions": 1,
            "candidates": [
                {
                    "name": "original",
                    "qualified": True,
                    "wall_ms": bundle_wall,
                    "acquire_ms": 0.0,
                    "bridge_ms": 0.0,
                },
                {
                    "name": "wasm",
                    "qualified": True,
                    "wall_ms": wasm_wall,
                    "acquire_ms": wasm["wasm"]["build_ms"],
                    "bridge_ms": 0.0,
                },
            ],
        },
    }


def resident_trials():
    report = load("resident-report")
    sessions = {entry["name"]: entry for entry in report["sessions"]}
    workloads = ("saved", "unseen")
    for prefix in ("node", "bun"):
        base = sessions[f"{prefix}-js"]
        for workload in workloads:
            base_samples = [row for row in base["fresh"] if row["workload"] == workload]
            candidate_samples = {
                name: [row for row in sessions[name]["fresh"] if row["workload"] == workload]
                for name in (f"{prefix}-native-string", f"{prefix}-native-shared")
            }
            assert base_samples
            for rows in candidate_samples.values():
                assert len(rows) == len(base_samples)

            def fresh_candidate(name, rows):
                # Separate steady wall work from per-session startup/acquisition.
                wall = [row["timing"]["process_total_ms"] - row["timing"]["startup_ready_ms"]
                        for row in rows]
                # Use the largest observed acquisition so it is never understated.
                acquire = max(row["timing"]["startup_ready_ms"] for row in rows)
                return {
                    "name": name,
                    "qualified": True,
                    "wall_ms": wall,
                    "acquire_ms": acquire,
                    "bridge_ms": 0.0,
                }

            yield {
                "id": f"resident-{prefix}-fresh-{workload}",
                "workload": f"resident-{workload}",
                "mode": "fresh-session",
                "source": "resident/evidence/report.json",
                "expected_selected": None,
                "input": {
                    "sessions": 1,
                    "candidates": [
                        fresh_candidate("original", base_samples),
                        *[
                            fresh_candidate(name, candidate_samples[name])
                            for name in (f"{prefix}-native-string", f"{prefix}-native-shared")
                        ],
                    ],
                },
            }

        for workload in workloads:
            base_cycles = [row for row in base["persistent"]["cycles"]
                           if row["workload"] == workload]
            candidate_cycles = {
                name: [row for row in sessions[name]["persistent"]["cycles"]
                       if row["workload"] == workload]
                for name in (f"{prefix}-native-string", f"{prefix}-native-shared")
            }
            assert base_cycles
            for rows in candidate_cycles.values():
                assert len(rows) == len(base_cycles)

            def persistent_candidate(name, config_name, rows):
                config = sessions[config_name]
                return {
                    "name": name,
                    "qualified": True,
                    "wall_ms": [row["timing"]["cycle_ms"] for row in rows],
                    "acquire_ms": config["acquisition"]["persistent_startup_ready_ms"],
                    "bridge_ms": 0.0,
                }

            # The report amortizes persistent startup acquisition over its five
            # warm sessions; keep that actual session count even when this
            # workload contributes only its saved or unseen subset of cycles.
            yield {
                "id": f"resident-{prefix}-persistent-{workload}",
                "workload": f"resident-{workload}",
                "mode": "persistent-session",
                "source": "resident/evidence/report.json",
                "expected_selected": None,
                "input": {
                    "sessions": 5,
                    "candidates": [
                        persistent_candidate("original", f"{prefix}-js", base_cycles),
                        *[
                            persistent_candidate(name, name, candidate_cycles[name])
                            for name in (f"{prefix}-native-string", f"{prefix}-native-shared")
                        ],
                    ],
                },
            }


def all_cases():
    cases = list(suite_trials()) + list(resident_trials())
    ids = [case["id"] for case in cases]
    assert len(ids) == len(set(ids))
    return cases


def dump(value) -> str:
    return json.dumps(value, indent=2) + "\n"


def run_binary(binary: Path, input_text: str) -> str:
    proc = subprocess.run(
        [str(binary)],
        input=input_text,
        text=True,
        capture_output=True,
        check=False,
        timeout=30,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"pack-place failed ({proc.returncode}): {proc.stderr.strip()}"
        )
    json.loads(proc.stdout)
    return proc.stdout


def build_evidence(cases, results) -> dict:
    trial_rows = []
    for case in cases:
        result = results[case["id"]]
        if result["advisory_only"] is not True:
            raise AssertionError(f"{case['id']}: missing advisory marker")
        expected = case["expected_selected"]
        if expected is not None and result["selected"] != expected:
            raise AssertionError(f"{case['id']}: expected {expected}, got {result['selected']}")
        trial_rows.append({
            "id": case["id"],
            "workload": case["workload"],
            "mode": case["mode"],
            "source": case["source"],
            "input": f"trials/inputs/{case['id']}.json",
            "result": f"trials/results/{case['id']}.json",
            "sessions": case["input"]["sessions"],
            "selected": result["selected"],
            "selected_median_ms": result["selected_median_ms"],
            "reason": result["reason"],
            "expected_selected": case["expected_selected"],
            "advisory_only": result["advisory_only"],
        })
    return {
        "schema": "ozma.claude_bench.acquire.place.trials/1",
        "command": "pack-place < trials/inputs/<id>.json > trials/results/<id>.json",
        "sources": {
            name: {"path": str(path.relative_to(BENCH)), "sha256": sha256(path)}
            for name, path in SOURCES.items()
        },
        "workloads": sorted({case["workload"] for case in cases}),
        "trials": trial_rows,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=HERE / "target" / "release" / "pack-place")
    parser.add_argument("--check", action="store_true",
                        help="verify existing trial files without writing")
    args = parser.parse_args()
    binary = args.binary.resolve()
    if not binary.is_file():
        parser.error(f"binary not found: {binary}")

    cases = all_cases()
    results = {}
    evidence = None
    if args.check:
        mismatches = []
        for case in cases:
            input_path = INPUTS / f"{case['id']}.json"
            result_path = RESULTS / f"{case['id']}.json"
            expected_input = dump(case["input"])
            if not input_path.is_file() or input_path.read_text() != expected_input:
                mismatches.append(f"{input_path.relative_to(HERE)} differs from extraction")
                continue
            output = run_binary(binary, expected_input)
            results[case["id"]] = json.loads(output)
            if not result_path.is_file() or result_path.read_text() != output:
                mismatches.append(f"{result_path.relative_to(HERE)} differs from fresh output")
        evidence = build_evidence(cases, results)
        if not EVIDENCE.is_file() or EVIDENCE.read_text() != dump(evidence):
            mismatches.append(f"{EVIDENCE.relative_to(HERE)} differs from fresh evidence")
        if mismatches:
            print("\n".join(mismatches), file=sys.stderr)
            return 1
        print(f"verified {len(cases)} separate workload trials")
        return 0

    INPUTS.mkdir(parents=True, exist_ok=True)
    RESULTS.mkdir(parents=True, exist_ok=True)
    EVIDENCE.parent.mkdir(parents=True, exist_ok=True)
    for case in cases:
        input_text = dump(case["input"])
        output = run_binary(binary, input_text)
        results[case["id"]] = json.loads(output)
        (INPUTS / f"{case['id']}.json").write_text(input_text)
        (RESULTS / f"{case['id']}.json").write_text(output)
    evidence = build_evidence(cases, results)
    EVIDENCE.write_text(dump(evidence))
    for row in evidence["trials"]:
        print(f"{row['id']}: {row['selected']} ({row['reason']})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
