#!/usr/bin/env python3
"""Verify graph evidence, generated output, Rust tests and fail-closed rules.

This script never modifies the upstream checkout.  Unsupported-change checks
run against disposable copies of the reviewed layout directory in /tmp/opencode.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
GENERATE = HERE / "generate.py"
RUST_DIR = HERE / "rust"
DEFAULT_SOURCE = Path("/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout")
DEFAULT_TARGET = Path("/tmp/opencode/claude-bench-kernel-target")
RESULTS = HERE / "results"

MUTATIONS = [
    {
        "name": "algorithm_operator_changed",
        "file": "truncate-start/truncate-start.ts",
        "old": "chargedWidth(candidate) + 1 > cells",
        "new": "chargedWidth(candidate) + 2 > cells",
        "expect": "unsupported algorithm change",
    },
    {
        "name": "algorithm_prefix_changed",
        "file": "truncate-start/truncate-start.ts",
        "old": "return `…${kept}`",
        "new": "return `...${kept}`",
        "expect": "unsupported algorithm change",
    },
    {
        "name": "algorithm_extra_top_level_statement",
        "file": "truncate-start/truncate-start.ts",
        "old": "import { chargedWidth } from '../charged-width'",
        "new": "import { chargedWidth } from '../charged-width'\nconst extra = 1",
        "expect": "unsupported top-level statement",
    },
    {
        "name": "algorithm_extra_import",
        "file": "truncate-start/truncate-start.ts",
        "old": "import { chargedWidth } from '../charged-width'",
        "new": "import { chargedWidth } from '../charged-width'\nimport { WIDE_RANGES } from '../cell-width'",
        "expect": "unexpected import",
    },
    {
        "name": "algorithm_export_renamed",
        "file": "truncate-start/truncate-start.ts",
        "old": "export function truncateStart(",
        "new": "export function truncatePath(",
        "expect": "exports changed",
    },
    {
        "name": "charged_width_literal_changed",
        "file": "charged-width/charged-width.ts",
        "old": "Math.max(1, cellWidth(character))",
        "new": "Math.max(2, cellWidth(character))",
        "expect": "unsupported algorithm change",
    },
    {
        "name": "cell_width_wide_value_changed",
        "file": "cell-width/cell-width.ts",
        "old": "isWide ? 2 : 1",
        "new": "isWide ? 3 : 1",
        "expect": "unsupported algorithm change",
    },
    {
        "name": "range_tuple_shape_changed",
        "file": "cell-width/wide-ranges/wide-ranges.ts",
        "old": "[0x1100, 0x115f]",
        "new": "[0x1100, 0x115f, 0x1200]",
        "expect": "unsupported constant shape",
    },
    {
        "name": "range_low_greater_than_high",
        "file": "cell-width/wide-ranges/wide-ranges.ts",
        "old": "[0x1100, 0x115f]",
        "new": "[0x1200, 0x1100]",
        "expect": "low > high",
    },
    {
        "name": "syntax_error",
        "file": "truncate-start/truncate-start.ts",
        "old": "  return `…${kept}`\n}",
        "new": "  return `…${kept}`\n",
        "expect": "syntax error",
    },
    {
        "name": "missing_dependency",
        "file": "cell-width/zero-width-ranges/zero-width-ranges.ts",
        "delete": True,
        "expect": "cannot resolve module",
    },
    {
        "name": "barrel_extra_reexport",
        "file": "cell-width/index.ts",
        "old": "export * from './wide-ranges'",
        "new": "export * from './wide-ranges'\nexport * from './missing'",
        "expect": "cannot resolve module",
    },
]


def run(command, *, cwd=None, env=None, text=True):
    return subprocess.run(command, cwd=cwd, env=env, capture_output=True, text=text, check=False)


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_graph(source: Path) -> dict:
    graph_path = RESULTS / "graph.json"
    graph = json.loads(graph_path.read_text())
    digest = graph.pop("digest_sha256")
    computed = hashlib.sha256(
        json.dumps(graph, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()
    if digest != computed:
        raise AssertionError("graph digest does not match graph content")
    for entry in graph["files"]:
        actual = sha256_file(source / entry["path"])
        if actual != entry["sha256"]:
            raise AssertionError(f"source file changed since graph evidence: {entry['path']}")
    kinds = {}
    for edge in graph["edges"]:
        kinds[edge["kind"]] = kinds.get(edge["kind"], 0) + 1
    for required in ("import", "import-symbol", "reexport", "call", "reference"):
        if kinds.get(required, 0) < 1:
            raise AssertionError(f"graph evidence lacks {required} edges")
    calls = {
        (edge["from"].split("#")[-1], edge["via"])
        for edge in graph["edges"]
        if edge["kind"] == "call"
    }
    expected_calls = {
        ("truncateStart", "chargedWidth"),
        ("chargedWidth", "cellWidth"),
    }
    if calls != expected_calls:
        raise AssertionError(f"call graph changed: {calls}")
    refs = {
        (edge["from"].split("#")[-1], edge["via"])
        for edge in graph["edges"]
        if edge["kind"] == "reference" and edge["from"].endswith("cell-width.ts#cellWidth")
    }
    if refs != {
        ("cellWidth", "FIRST_WIDE_POINT"),
        ("cellWidth", "WIDE_RANGES"),
        ("cellWidth", "ZERO_WIDTH_RANGES"),
    }:
        raise AssertionError(f"constant references changed: {refs}")
    values = {
        node["name"]: node["value"]
        for node in graph["nodes"]
        if node["kind"] == "constant"
    }
    generated = (RUST_DIR / "src" / "generated.rs").read_text()
    first = values["FIRST_WIDE_POINT"]
    for value in values["WIDE_RANGES"] + values["ZERO_WIDTH_RANGES"]:
        if f"(0x{value[0]:04x}, 0x{value[1]:04x})" not in generated:
            raise AssertionError(f"generated Rust lacks graph range {value}")
    if f"pub const FIRST_WIDE_POINT: u32 = 0x{first:04x};" not in generated:
        raise AssertionError("generated Rust lacks graph FIRST_WIDE_POINT")
    return {
        "digest_sha256": digest,
        "files": len(graph["files"]),
        "nodes": len(graph["nodes"]),
        "edges": len(graph["edges"]),
        "edge_kinds": kinds,
        "parser": graph["parser"],
    }


def check_current_generation() -> dict:
    proc = run([sys.executable, str(GENERATE), "--check"])
    if proc.returncode != 0:
        raise AssertionError(f"generated output is stale or generator refused:\n{proc.stderr}")
    return {
        "returncode": proc.returncode,
        "stdout": proc.stdout.strip(),
        "generated_sha256": sha256_file(RUST_DIR / "src" / "generated.rs"),
    }


def check_stale_check_guard() -> dict:
    with tempfile.TemporaryDirectory(prefix="kernel-stale-", dir="/tmp/opencode") as tmp:
        stale = Path(tmp) / "generated.rs"
        stale.write_text((RUST_DIR / "src" / "generated.rs").read_text() + "\n// drift\n")
        before = stale.read_bytes()
        proc = run([
            sys.executable, str(GENERATE), "--check", "--out", str(stale), "--no-graph"
        ])
        if proc.returncode == 0 or "stale" not in proc.stderr:
            raise AssertionError(f"stale generation check did not refuse: {proc.stderr}")
        if stale.read_bytes() != before:
            raise AssertionError("--check modified output")
        return {
            "returncode": proc.returncode,
            "stderr": proc.stderr.strip(),
            "output_unchanged": True,
        }


def run_fail_closed(source: Path) -> list[dict]:
    results = []
    with tempfile.TemporaryDirectory(prefix="kernel-mutations-", dir="/tmp/opencode") as tmp:
        tmp_path = Path(tmp)
        for spec in MUTATIONS:
            copy = tmp_path / spec["name"]
            shutil.copytree(source, copy)
            target = copy / spec["file"]
            if spec.get("delete"):
                target.unlink()
            else:
                original = target.read_text()
                if spec["old"] not in original:
                    raise AssertionError(
                        f"mutation fixture text not found in {spec['file']}: {spec['old']!r}"
                    )
                target.write_text(original.replace(spec["old"], spec["new"], 1))
            out = tmp_path / f"{spec['name']}.rs"
            graph_out = tmp_path / f"{spec['name']}.graph.json"
            proc = run([
                sys.executable, str(GENERATE),
                "--source", str(copy),
                "--out", str(out),
                "--graph-out", str(graph_out),
            ])
            if proc.returncode == 0:
                raise AssertionError(f"mutation {spec['name']} was not refused")
            if out.exists() or graph_out.exists():
                raise AssertionError(f"mutation {spec['name']} wrote an output")
            if "generate.py: refused:" not in proc.stderr:
                raise AssertionError(
                    f"mutation {spec['name']} refusal lacked diagnostic: {proc.stderr}"
                )
            if spec["expect"] not in proc.stderr:
                raise AssertionError(
                    f"mutation {spec['name']} refusal {proc.stderr!r} lacks {spec['expect']!r}"
                )
            results.append({
                "name": spec["name"],
                "file": spec["file"],
                "returncode": proc.returncode,
                "stderr": proc.stderr.strip(),
                "output_written": False,
            })
    return results


def run_supported_changes(source: Path) -> list[dict]:
    results = []
    with tempfile.TemporaryDirectory(prefix="kernel-positive-", dir="/tmp/opencode") as tmp:
        tmp_path = Path(tmp)
        # 1. A reviewed data-table update is parsed from the graph and regenerated.
        copy = tmp_path / "data-update"
        shutil.copytree(source, copy)
        ranges = copy / "cell-width/wide-ranges/wide-ranges.ts"
        original = ranges.read_text()
        ranges.write_text(original.replace("[0x1100, 0x115f]", "[0x1101, 0x115f]", 1))
        out = tmp_path / "data-update.rs"
        graph_out = tmp_path / "data-update.graph.json"
        proc = run([
            sys.executable, str(GENERATE),
            "--source", str(copy), "--out", str(out), "--graph-out", str(graph_out),
        ])
        if proc.returncode != 0:
            raise AssertionError(f"supported range data update was refused: {proc.stderr}")
        rendered = out.read_text()
        if "(0x1101, 0x115f)" not in rendered:
            raise AssertionError("generated Rust did not carry updated range data")
        results.append({
            "name": "supported_range_data_update",
            "returncode": proc.returncode,
            "regenerated_value_present": True,
        })
        # 2. Comments/whitespace outside the syntax shape are accepted.
        copy = tmp_path / "comment-update"
        shutil.copytree(source, copy)
        entry = copy / "truncate-start/truncate-start.ts"
        entry.write_text(entry.read_text() + "\n// docs-only change\n")
        out = tmp_path / "comment-update.rs"
        graph_out = tmp_path / "comment-update.graph.json"
        proc = run([
            sys.executable, str(GENERATE),
            "--source", str(copy), "--out", str(out), "--graph-out", str(graph_out),
        ])
        if proc.returncode != 0:
            raise AssertionError(f"comment-only source change was refused: {proc.stderr}")
        if "pub fn truncate_start" not in out.read_text():
            raise AssertionError("comment-only regeneration lost the candidate function")
        results.append({
            "name": "supported_comment_only_change",
            "returncode": proc.returncode,
            "regenerated_function_present": True,
        })
    return results


def run_rust_checks() -> dict:
    target = Path(os.environ.get("CARGO_TARGET_DIR", str(DEFAULT_TARGET)))
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target)
    commands = [
        ["cargo", "test", "--offline", "--locked", "--manifest-path", str(RUST_DIR / "Cargo.toml")],
        ["cargo", "build", "--release", "--offline", "--locked",
         "--manifest-path", str(RUST_DIR / "Cargo.toml")],
    ]
    results = []
    for command in commands:
        proc = run(command, env=env)
        if proc.returncode != 0:
            raise AssertionError(
                f"Rust check failed: {' '.join(command)}\n{proc.stdout}\n{proc.stderr}"
            )
        summary = [line.strip() for line in (proc.stdout + proc.stderr).splitlines()
                   if "test result:" in line or "Finished" in line]
        results.append({
            "command": " ".join(command[:2]),
            "returncode": proc.returncode,
            "summary": summary,
        })
    return {"target_dir": str(target), "commands": results}


def main() -> int:
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--source", type=Path, default=DEFAULT_SOURCE)
    cli.add_argument("--output", type=Path, default=RESULTS / "generation.json")
    args = cli.parse_args()
    source = args.source.resolve()
    if not source.is_dir():
        cli.error(f"source layout directory not found: {source}")
    graph = check_graph(source)
    current = check_current_generation()
    stale = check_stale_check_guard()
    rust = run_rust_checks()
    failures = run_fail_closed(source)
    positives = run_supported_changes(source)
    report = {
        "schema": "claude-bench-kernel.generation.v1",
        "date_utc": datetime.now(UTC).isoformat(timespec="seconds"),
        "source": str(source),
        "graph": graph,
        "current_generation": current,
        "stale_check": stale,
        "rust_checks": rust,
        "fail_closed": failures,
        "supported_changes": positives,
        "summary": {
            "fail_closed_cases": len(failures),
            "fail_closed_all_refused_without_output": True,
            "supported_cases": len(positives),
            "rust_tests_passed": True,
        },
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print(json.dumps(report["summary"], indent=2))
    print(f"fail-closed cases: {', '.join(item['name'] for item in failures)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
