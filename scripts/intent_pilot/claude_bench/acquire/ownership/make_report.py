#!/usr/bin/env python3
"""Collect Rust decisions for the representative graph into report.json.

Python only runs the Rust binary and formats its JSON decisions; classification,
rejection checks and placement decisions all happen inside `ownership`.
"""

import hashlib
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPORT_SCHEMA = "ozma.claude_bench.acquire.ownership.report/1"

PLAN_SCENARIOS = [
    ("sessions-1-generous", 1, 300_000_000),
    ("sessions-1-tight", 1, 250_000_000),
    ("sessions-4-generous", 4, 800_000_000),
    ("sessions-4-tight", 4, 500_000_000),
    ("sessions-8-generous", 8, 1_400_000_000),
    ("sessions-8-tight", 8, 900_000_000),
]


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def sha256_sources(paths):
    hasher = hashlib.sha256()
    for path in paths:
        hasher.update(str(path.relative_to(HERE)).encode("utf-8"))
        hasher.update(b"\0")
        hasher.update(Path(path).read_bytes())
        hasher.update(b"\0")
    return hasher.hexdigest()


def find_binary():
    for candidate in (
        HERE / "target" / "release" / "ownership",
        HERE / "target" / "debug" / "ownership",
    ):
        if candidate.exists():
            return candidate
    raise SystemExit("ownership binary not found; run cargo build --release --offline")


def run_binary(binary, args, stdin=None):
    return subprocess.run(
        [str(binary)] + args,
        input=stdin,
        text=True,
        capture_output=True,
        check=False,
        cwd=HERE,
    )


def error_result(completed):
    payload = json.loads(completed.stderr)
    return {
        "exit_code": completed.returncode,
        "rejected": completed.returncode != 0,
        "code": payload["error"]["code"],
        "message": payload["error"]["message"],
        "nodes": payload["error"].get("nodes", []),
        "details": payload["error"].get("details"),
    }


def write_temp_json(directory, name, value):
    path = Path(directory) / name
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return path


def plan_summary(report):
    non_resident = [
        {
            "id": node["id"],
            "class": node["class"],
            "representation": node["representation"],
            "resident_bytes_total": node["resident_bytes_total"],
            "latency_ms_per_session": node["latency_ms_per_session"],
            "budget_adjusted": node["budget_adjusted"],
        }
        for node in report["nodes"]
        if node["representation"] != "resident"
    ]
    return {
        "baseline": report["baseline"],
        "plan": report["plan"],
        "savings": report["savings"],
        "summary": report["summary"],
        "constraints": report["constraints"],
        "non_resident_nodes": non_resident,
    }


def cargo_check(cwd, command):
    completed = subprocess.run(command, cwd=cwd, text=True, capture_output=True, check=False)
    return {
        "command": " ".join(command),
        "exit_code": completed.returncode,
        "passed": completed.returncode == 0,
    }, completed


def main():
    binary = find_binary()
    graph_path = HERE / "graph.json"
    measurements_path = HERE / "measurements.json"
    evidence_path = HERE.parent / "terminal-claude-long.json"
    graph = json.loads(graph_path.read_text(encoding="utf-8"))
    measurements = json.loads(measurements_path.read_text(encoding="utf-8"))

    classification_run = run_binary(
        binary, ["classify", "--graph", str(graph_path)]
    )
    if classification_run.returncode != 0:
        raise SystemExit(f"classification failed: {classification_run.stderr}")
    classification = json.loads(classification_run.stdout)

    plans = []
    for scenario, sessions, budget in PLAN_SCENARIOS:
        completed = run_binary(
            binary,
            [
                "plan",
                "--graph",
                str(graph_path),
                "--measurements",
                str(measurements_path),
                "--sessions",
                str(sessions),
                "--budget-bytes",
                str(budget),
            ],
        )
        if completed.returncode != 0:
            raise SystemExit(f"plan {scenario} failed: {completed.stderr}")
        report = json.loads(completed.stdout)
        entry = {
            "scenario": scenario,
            "sessions": sessions,
            "budget_bytes": budget,
            "exit_code": completed.returncode,
        }
        entry.update(plan_summary(report))
        plans.append(entry)

    rejections = []
    with tempfile.TemporaryDirectory() as directory:
        temp = Path(directory)

        # Infeasible budget controls.
        for sessions in (1, 8):
            completed = run_binary(
                binary,
                [
                    "plan",
                    "--graph",
                    str(graph_path),
                    "--measurements",
                    str(measurements_path),
                    "--sessions",
                    str(sessions),
                    "--budget-bytes",
                    "100000000",
                ],
            )
            entry = {"scenario": f"infeasible-sessions-{sessions}"}
            entry.update(error_result(completed))
            rejections.append(entry)

        # Stale measurement controls.
        stale = json.loads(json.dumps(measurements))
        stale["graph_sha256"] = "0" * 64
        stale_path = write_temp_json(temp, "stale-hash.json", stale)
        completed = run_binary(
            binary,
            [
                "plan",
                "--graph",
                str(graph_path),
                "--measurements",
                str(stale_path),
                "--sessions",
                "1",
                "--budget-bytes",
                "300000000",
            ],
        )
        entry = {"scenario": "stale-measurement-digest"}
        entry.update(error_result(completed))
        rejections.append(entry)

        stale_turn = json.loads(json.dumps(measurements))
        stale_turn["measured_turn"] = 649
        stale_turn_path = write_temp_json(temp, "stale-turn.json", stale_turn)
        completed = run_binary(
            binary,
            [
                "plan",
                "--graph",
                str(graph_path),
                "--measurements",
                str(stale_turn_path),
                "--sessions",
                "1",
                "--budget-bytes",
                "300000000",
            ],
        )
        entry = {"scenario": "stale-measurement-turn"}
        entry.update(error_result(completed))
        rejections.append(entry)

        # Graph rejection controls derived from the representative graph.
        def classify_modified(name, mutate):
            modified = json.loads(json.dumps(graph))
            mutate(modified)
            path = write_temp_json(temp, f"{name}.json", modified)
            completed = run_binary(binary, ["classify", "--graph", str(path)])
            entry = {"scenario": name}
            entry.update(error_result(completed))
            rejections.append(entry)

        classify_modified(
            "unknown-schema",
            lambda value: value.__setitem__(
                "schema", "ozma.claude_bench.acquire.ownership.graph/999"
            ),
        )

        def ambiguous(value):
            for node in value["nodes"]:
                if node["id"] == "session.metadata":
                    node["owner"] = "ambiguous"
                    break

        classify_modified("ambiguous-ownership", ambiguous)

        def cycle(value):
            for node in value["nodes"]:
                if node["id"] == "session.transcript.messages":
                    node["reconstructible_from"] = ["context.tokenized_prompt"]
                    break

        classify_modified("reconstructibility-cycle", cycle)

        def shared_mutation(value):
            value["alias_edges"].append(
                {"from": "turn.working_buffer", "to": "turn.parser_scratch"}
            )

        classify_modified("mutation-reaches-shared", shared_mutation)

        def pending_evictable(value):
            for node in value["nodes"]:
                if node["id"] == "pending.tool_operation":
                    node["evictable"] = True
                    break

        classify_modified("pending-side-effect-evictable", pending_evictable)

    # Verification commands (fmt, clippy, tests).
    fmt_result, _ = cargo_check(HERE, ["cargo", "fmt", "--check"])
    clippy_result, _ = cargo_check(
        HERE, ["cargo", "clippy", "--offline", "--all-targets", "--", "-D", "warnings"]
    )
    test_result, test_completed = cargo_check(HERE, ["cargo", "test", "--offline"])
    test_counts = [
        int(match) for match in re.findall(r"running (\d+) tests", test_completed.stdout)
    ]
    test_result["tests_run"] = sum(test_counts)
    python_result, python_completed = cargo_check(
        HERE, [sys.executable, "-m", "unittest", "-v", "test_extractor.py"]
    )
    python_match = re.search(r"Ran (\d+) tests", python_completed.stderr)
    python_result["tests_run"] = int(python_match.group(1)) if python_match else 0

    rust_sources = sorted((HERE / "src").glob("*.rs")) + sorted(
        (HERE / "tests").glob("*.rs")
    )
    artifacts = {
        "graph.json": {
            "path": "graph.json",
            "sha256": sha256_file(graph_path),
            "bytes": graph_path.stat().st_size,
        },
        "measurements.json": {
            "path": "measurements.json",
            "sha256": sha256_file(measurements_path),
            "bytes": measurements_path.stat().st_size,
        },
        "extractor": {
            "path": "extract_ownership_graph.py",
            "sha256": sha256_file(HERE / "extract_ownership_graph.py"),
        },
        "report_generator": {
            "path": "make_report.py",
            "sha256": sha256_file(HERE / "make_report.py"),
        },
        "rust_sources_sha256": sha256_sources(rust_sources),
        "rust_binary": {
            "path": str(binary.relative_to(HERE)),
            "sha256": sha256_file(binary),
        },
    }
    evidence_json = json.loads(evidence_path.read_text(encoding="utf-8"))
    evidence_rows = evidence_json["rows"]
    evidence = {
        "path": "../terminal-claude-long.json",
        "sha256": sha256_file(evidence_path),
        "host": evidence_json["host"],
        "turns": 650,
        "response_lines": evidence_json["lines"],
        "history_response_bytes": sum(
            row["response_bytes"] for row in evidence_rows if row["turn"] >= 1
        ),
        "measured_pss_bytes": evidence_rows[-1]["Pss"] * 1024,
        "measured_rss_bytes": evidence_rows[-1]["Rss"] * 1024,
    }
    expected_rejections = {
        "infeasible-sessions-1": "infeasible_budget",
        "infeasible-sessions-8": "infeasible_budget",
        "stale-measurement-digest": "stale_measurements",
        "stale-measurement-turn": "stale_measurements",
        "unknown-schema": "unknown_schema",
        "ambiguous-ownership": "ambiguous_ownership",
        "reconstructibility-cycle": "reconstructibility_cycle",
        "mutation-reaches-shared": "mutation_reaches_shared",
        "pending-side-effect-evictable": "pending_side_effect_evictable",
    }
    rejections_ok = len(rejections) == len(expected_rejections) and all(
        rejection["rejected"]
        and rejection["code"] == expected_rejections.get(rejection["scenario"])
        for rejection in rejections
    )
    all_passed = (
        classification_run.returncode == 0
        and all(plan["exit_code"] == 0 for plan in plans)
        and rejections_ok
        and fmt_result["passed"]
        and clippy_result["passed"]
        and test_result["passed"]
        and python_result["passed"]
        and sum(node["pss_bytes"] for node in measurements["nodes"])
        == evidence["measured_pss_bytes"]
    )
    report = {
        "schema": REPORT_SCHEMA,
        "scope": "F2/F10 ownership classification and memory-budget placement/eviction policy",
        "all_passed": all_passed,
        "evidence": evidence,
        "artifacts": artifacts,
        "extractor": {
            "graph_sha256": measurements["graph_sha256"],
            "node_count": len(graph["nodes"]),
            "alias_edges": len(graph["alias_edges"]),
            "values_partition_measured_pss": True,
        },
        "classification": {
            "command": "ownership classify --graph graph.json",
            "exit_code": classification_run.returncode,
            "graph_sha256": classification["graph_sha256"],
            "session": classification["session"],
            "summary": classification["summary"],
            "node_classes": {
                node["id"]: {
                    "class": node["class"],
                    "protected": node["protected"],
                    "evictable": node["evictable"],
                }
                for node in classification["nodes"]
            },
        },
        "plans": plans,
        "rejections": rejections,
        "verification": {
            "cargo_fmt_check": fmt_result,
            "cargo_clippy": clippy_result,
            "cargo_test": test_result,
            "python_unittest": python_result,
        },
    }
    (HERE / "report.json").write_text(
        json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(json.dumps({"report": "report.json", "all_passed": all_passed}, indent=2))
    if not all_passed:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
