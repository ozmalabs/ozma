#!/usr/bin/env python3
"""Browser computation substitution pilot J9.

Uses the existing generated_pilot adapter/generator on an additional authored
pure safe-integer JS function (list window remaining bound), compiles the
generated Rust with rustc, then compares Firefox and Chromium DOM/callback
traces for:
  - original local browser computation,
  - delegated computation through a Playwright exposed binding to the native
    Rust runner,
  - delegation disabled (local fallback),
  - binding failure (local fallback, one callback per operation),
  - a changed-operation native control that must be detected as different.

Python is used only for I/O, process orchestration and trace comparisons.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(os.path.abspath(__file__)).parent
INTENT = HERE.parent
GENERATED = INTENT / "generated_pilot"
ADAPTER = GENERATED / "adapter.py"
GENERATOR = GENERATED / "target" / "release" / "generated_pilot"
RESULTS = HERE / "results"
BUILD = HERE / "build"
WINDOW_JS = HERE / "js" / "window_remaining.js"
CHANGED_JS = HERE / "js" / "window_changed.js"
HOST_JS = HERE / "js" / "host.js"
HARNESS = HERE / "browser_harness.py"

# Deterministic browser operations: offset, count, total. Values stay inside
# the safe integer range; some operations exercise boundaries and negatives.
INPUTS = [
    [0, 8, 100],
    [8, 8, 100],
    [16, 8, 100],
    [0, 5, 5],
    [5, 0, 5],
    [10, 3, 9],
    [90, 15, 100],
    [2, 7, 64],
    [1, 1, 3],
    [0, 0, 0],
    [33, 10, 200],
    [0, 20, 17],
    [-5, 12, 40],
    [9007199254739000, 1000, 9007199254740991],
]


def find_workspace() -> Path:
    here = Path(os.path.abspath(__file__)).parent
    for ancestor in (here, *here.parents):
        if (ancestor / "ozagia" / ".venv" / "bin" / "python").exists():
            return ancestor
        sibling = ancestor.parent / "ozmadev"
        if (sibling / "ozagia" / ".venv" / "bin" / "python").exists():
            return sibling
    return here.parents[4]


WORKSPACE = find_workspace()


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(cmd: list[str], *, input_bytes: bytes | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd,
        cwd=HERE,
        input=input_bytes,
        capture_output=True,
        timeout=180,
        check=False,
    )


def require_ok(proc: subprocess.CompletedProcess, label: str) -> None:
    if proc.returncode != 0:
        raise RuntimeError(
            f"{label} failed (rc={proc.returncode})\n"
            f"stdout: {proc.stdout.decode('utf-8', 'replace')}\n"
            f"stderr: {proc.stderr.decode('utf-8', 'replace')}"
        )


def generate_one(adapter_python: str, source: Path, graph_path: Path,
                 rust_path: Path) -> dict:
    adapter_proc = run([adapter_python, str(ADAPTER), str(source), str(graph_path)])
    require_ok(adapter_proc, f"adapter {source.name}")
    adapter_summary = json.loads(adapter_proc.stdout.decode("utf-8"))

    if not GENERATOR.exists():
        raise RuntimeError(
            f"existing generator missing at {GENERATOR}; run "
            f"`python3 {GENERATED / 'run_pilot.py'}` first"
        )
    gen_proc = run([str(GENERATOR), str(graph_path), str(rust_path)])
    require_ok(gen_proc, f"generator {source.name}")
    generation = json.loads(gen_proc.stdout.decode("utf-8"))
    return {
        "source": str(source.relative_to(HERE)),
        "source_sha256": sha256_file(source),
        "adapter": adapter_summary,
        "graph_sha256": sha256_file(graph_path),
        "rust_sha256": sha256_file(rust_path),
        "generation": generation,
    }


def walk_diff(left, right, path: str = "$") -> list[dict]:
    """Return structural differences between two JSON values."""
    if type(left) is not type(right):
        return [{"path": path, "left": left, "right": right}]
    if isinstance(left, dict):
        diffs = []
        for key in sorted(set(left) | set(right)):
            child_path = f"{path}.{key}"
            if key not in left or key not in right:
                diffs.append({
                    "path": child_path,
                    "left": left.get(key),
                    "right": right.get(key),
                })
            else:
                diffs.extend(walk_diff(left[key], right[key], child_path))
        return diffs
    if isinstance(left, list):
        if len(left) != len(right):
            return [{"path": path + ".length", "left": len(left), "right": len(right)}]
        diffs = []
        for index, (lvalue, rvalue) in enumerate(zip(left, right)):
            diffs.extend(walk_diff(lvalue, rvalue, f"{path}[{index}]"))
        return diffs
    if left != right:
        return [{"path": path, "left": left, "right": right}]
    return []


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--adapter-python",
        default=str(WORKSPACE / "ozagia" / ".venv" / "bin" / "python"),
    )
    parser.add_argument(
        "--browser-python",
        default="/usr/bin/python3" if Path("/usr/bin/python3").exists() else "python3",
    )
    args = parser.parse_args()

    RESULTS.mkdir(parents=True, exist_ok=True)
    BUILD.mkdir(parents=True, exist_ok=True)

    graph_path = RESULTS / "graph.json"
    changed_graph_path = RESULTS / "changed_graph.json"
    rust_path = RESULTS / "window_remaining.rs"
    changed_rust_path = RESULTS / "window_changed.rs"

    window_info = generate_one(args.adapter_python, WINDOW_JS, graph_path, rust_path)
    changed_info = generate_one(
        args.adapter_python, CHANGED_JS, changed_graph_path, changed_rust_path
    )

    runner = BUILD / "window_remaining_runner"
    changed_runner = BUILD / "window_changed_runner"
    for source, binary, label in [
        (rust_path, runner, "window_remaining"),
        (changed_rust_path, changed_runner, "window_changed"),
    ]:
        rustc_proc = run([
            "rustc", "--edition=2021", "-O", str(source), "-o", str(binary)
        ])
        require_ok(rustc_proc, f"rustc {label}")
    rustc_version = run(["rustc", "--version"]).stdout.decode("utf-8").strip()

    inputs_path = BUILD / "inputs.json"
    inputs_path.write_text(json.dumps(INPUTS) + "\n", encoding="utf-8")
    (RESULTS / "inputs.json").write_text(
        json.dumps(INPUTS, indent=2) + "\n", encoding="utf-8"
    )

    harness_proc = run([
        args.browser_python,
        str(HARNESS),
        "--runner", str(runner),
        "--changed-runner", str(changed_runner),
        "--window-js", str(WINDOW_JS),
        "--host-js", str(HOST_JS),
        "--inputs", str(inputs_path),
    ])
    require_ok(harness_proc, "browser harness")
    harness = json.loads(harness_proc.stdout.decode("utf-8"))

    op_count = len(INPUTS)
    fail_indices = set(harness["fail_indices"])
    failures: list[str] = []
    controls: dict[str, dict] = {}

    for engine_name in ("firefox", "chromium"):
        engine = harness["engines"][engine_name]
        scenarios = engine["scenarios"]
        baseline = scenarios["baseline"]
        base_trace = baseline["trace"]
        base_callbacks = base_trace["callbacks"]

        if len(base_callbacks) != op_count:
            failures.append(
                f"{engine_name}: baseline callback count {len(base_callbacks)} != {op_count}"
            )
        if [item["seq"] for item in base_callbacks] != list(range(1, op_count + 1)):
            failures.append(f"{engine_name}: baseline callback sequence not 1..N")
        if [item["op"] for item in base_callbacks] != list(range(op_count)):
            failures.append(f"{engine_name}: baseline callback operation order mismatch")

        delegated = scenarios["delegated"]
        if delegated["trace"] != base_trace:
            failures.append(f"{engine_name}: delegated trace differs from baseline")
        dd = delegated["diagnostics"]
        if dd["bindingAttempts"] != op_count or dd["nativeSuccess"] != op_count:
            failures.append(f"{engine_name}: delegated did not use native for every op")
        if dd["fallbackCalls"] != 0 or dd["localCalls"] != 0 or dd["errors"]:
            failures.append(f"{engine_name}: delegated unexpectedly fell back")
        if dd["sources"] != ["native"] * op_count:
            failures.append(f"{engine_name}: delegated sources not all native")
        if dd["callbacksEmitted"] != op_count:
            failures.append(f"{engine_name}: delegated duplicate/missing callback")
        controls[f"{engine_name}.delegated"] = {
            "matches_baseline": delegated["trace"] == base_trace,
            "diagnostics": dd,
        }

        disabled = scenarios["disabled"]
        if disabled["trace"] != base_trace:
            failures.append(f"{engine_name}: disabled trace differs from baseline")
        dsd = disabled["diagnostics"]
        if dsd["bindingAttempts"] != 0 or dsd["nativeSuccess"] != 0:
            failures.append(f"{engine_name}: disabled still called native binding")
        if dsd["localCalls"] != op_count or dsd["fallbackCalls"] != 0:
            failures.append(f"{engine_name}: disabled did not compute locally once per op")
        if dsd["sources"] != ["local"] * op_count or dsd["callbacksEmitted"] != op_count:
            failures.append(f"{engine_name}: disabled callback/source mismatch")
        controls[f"{engine_name}.disabled"] = {
            "matches_baseline": disabled["trace"] == base_trace,
            "diagnostics": dsd,
        }

        failure = scenarios["failure_fallback"]
        if failure["trace"] != base_trace:
            failures.append(f"{engine_name}: failure fallback trace differs from baseline")
        fd = failure["diagnostics"]
        expected_sources = [
            "fallback" if index in fail_indices else "native"
            for index in range(op_count)
        ]
        if fd["bindingAttempts"] != op_count:
            failures.append(f"{engine_name}: failure did not attempt binding per op")
        if fd["nativeSuccess"] != op_count - len(fail_indices):
            failures.append(f"{engine_name}: failure native success count mismatch")
        if fd["fallbackCalls"] != len(fail_indices):
            failures.append(f"{engine_name}: failure fallback count mismatch")
        if len(fd["errors"]) != len(fail_indices):
            failures.append(f"{engine_name}: failure error count mismatch")
        if fd["sources"] != expected_sources:
            failures.append(f"{engine_name}: failure fallback source sequence mismatch")
        if fd["callbacksEmitted"] != op_count:
            failures.append(f"{engine_name}: failure fallback duplicated or lost callback")
        if len(failure["trace"]["callbacks"]) != op_count:
            failures.append(f"{engine_name}: failure trace callback count mismatch")
        controls[f"{engine_name}.failure_fallback"] = {
            "matches_baseline": failure["trace"] == base_trace,
            "failed_indices": sorted(fail_indices),
            "diagnostics": fd,
            "callback_count": len(failure["trace"]["callbacks"]),
            "duplicate_callback": fd["callbacksEmitted"] != op_count,
        }

        changed = scenarios["changed_operation"]
        changed_trace = changed["trace"]
        changed_diffs = walk_diff(base_trace, changed_trace)
        changed_callback_diffs = [
            diff for diff in changed_diffs if diff["path"].startswith("$.callbacks")
        ]
        if not changed_diffs:
            failures.append(f"{engine_name}: changed operation control was not detected")
        if len(changed_trace["callbacks"]) != op_count:
            failures.append(f"{engine_name}: changed operation callback count mismatch")
        if changed["diagnostics"]["sources"] != ["native"] * op_count:
            failures.append(f"{engine_name}: changed operation did not run native")
        controls[f"{engine_name}.changed_operation"] = {
            "detected_as_different": bool(changed_diffs),
            "diff_count": len(changed_diffs),
            "callback_diff_count": len(changed_callback_diffs),
            "sample_diffs": changed_diffs[:5],
            "diagnostics": changed["diagnostics"],
        }

    # Cross-browser check: every scenario's DOM/callback trace must agree.
    cross_browser = {}
    firefox_scenarios = harness["engines"]["firefox"]["scenarios"]
    chromium_scenarios = harness["engines"]["chromium"]["scenarios"]
    for scenario_name in firefox_scenarios:
        equal = (
            firefox_scenarios[scenario_name]["trace"]
            == chromium_scenarios[scenario_name]["trace"]
        )
        cross_browser[scenario_name] = equal
        if not equal:
            failures.append(f"cross-browser trace mismatch in {scenario_name}")

    result = {
        "ok": not failures,
        "pilot": "J9 separate browser computation substitution",
        "engines": {
            "firefox": harness["engines"]["firefox"]["engine"],
            "chromium": harness["engines"]["chromium"]["engine"],
            "rust": rustc_version,
        },
        "inputs": {
            "count": op_count,
            "operations": INPUTS,
            "fail_indices": sorted(fail_indices),
        },
        "artifacts": {
            "window": window_info,
            "changed_operation_control": changed_info,
        },
        "checks": {
            "browser_original_baseline_captured": True,
            "delegated_native_matches_baseline": all(
                controls[f"{e}.delegated"]["matches_baseline"]
                for e in ("firefox", "chromium")
            ),
            "disabled_fallback_matches_baseline": all(
                controls[f"{e}.disabled"]["matches_baseline"]
                for e in ("firefox", "chromium")
            ),
            "failure_fallback_without_duplicate_callback": all(
                controls[f"{e}.failure_fallback"]["matches_baseline"]
                and not controls[f"{e}.failure_fallback"]["duplicate_callback"]
                and controls[f"{e}.failure_fallback"]["callback_count"] == op_count
                for e in ("firefox", "chromium")
            ),
            "changed_operation_detected": all(
                controls[f"{e}.changed_operation"]["detected_as_different"]
                for e in ("firefox", "chromium")
            ),
            "cross_browser_scenario_traces_equal": all(cross_browser.values()),
        },
        "cross_browser_traces_equal": cross_browser,
        "controls": controls,
        "failures": failures,
    }

    (RESULTS / "generation.json").write_text(
        json.dumps(
            {
                "window": window_info,
                "changed_operation_control": changed_info,
            },
            indent=2,
            sort_keys=True,
        ) + "\n",
        encoding="utf-8",
    )
    (RESULTS / "browser_traces.json").write_text(
        json.dumps(harness, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    (RESULTS / "results.json").write_text(
        json.dumps(result, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )

    print(json.dumps({
        "ok": result["ok"],
        "engines": result["engines"],
        "operations": op_count,
        "checks": result["checks"],
        "failures": failures,
    }, indent=2, sort_keys=True))
    if failures:
        return 1
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print(f"browser pilot failed: {error}", file=sys.stderr)
        raise
