#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C2 gate: replay the C0 scenarios against ozma-core-nodes-testserver and
judge every difference from the Python baseline.

1. Runs the C0 harness (``core_replay.py --target-config replay/target.json
   --out OUT/c0``). The harness applies normalisation N1-N8 and the allowed
   differences A1-A8 and writes ``comparison.json``.
2. Every remaining difference in a gate scenario must be listed in
   ``replay/expectations/<scenario>.json`` for that step and kind, with the
   D-fix it comes from. Each listed step's ``expect`` values, and its
   ``events_include`` / ``events_exclude`` topics, are then checked on the
   candidate record, so a D-fix is accepted only with its new behaviour.
3. Runs the candidate-only D-fix scenarios in ``replay/scenarios`` through the
   same harness code (``run_scenario``) and requires every ``expect`` to hold.

Scenarios that need routes neither C2 nor its stand-ins serve (users CRUD,
seat groups, supervisor) are reported, not judged.

    python3 ozma-controller-core/replay/run_candidate.py \
        --harness ../ozma/tools/controller_migration/core_replay.py --out /tmp/c2-replay
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
EXPECTATIONS = HERE / "expectations"
SCENARIOS = HERE / "scenarios"
TARGET = HERE / "target.json"

# Scenarios whose routes C2 (or the stand-ins for its dependencies) serve.
GATE = [
    "01-register-profiles", "02-reregister", "03-heartbeat", "04-focus", "05-scenario-focus",
    "06-node-token-auth", "07-node-token-open", "08-token-fallback", "11-restart-recovery",
    "12-node-removal", "13-node-removal-auth", "15-node-fields", "16-node-sessions-errors",
]
# Need users CRUD, seat groups, my/seats or supervisor routes (C1 / seats / status).
REPORTED = ["09-users-scopes", "10-auth-disabled", "14-status-events"]


def get_path(obj, path):
    cur = obj
    for part in path:
        if isinstance(cur, dict) and part in cur:
            cur = cur[part]
        elif isinstance(cur, list) and str(part).isdigit() and int(part) < len(cur):
            cur = cur[int(part)]
        else:
            return None
    return cur


def topics(step):
    return [e.get("type") for e in (step.get("events") or [])]


def check_expectations(name, record, diffs):
    """Return (problems, accepted, evidence_checked)."""
    problems = []
    path = EXPECTATIONS / f"{name}.json"
    exp = json.loads(path.read_text())["steps"] if path.exists() else []
    by_step = {e["step"]: e for e in exp}
    accepted = []
    for d in diffs:
        step_no = int(str(d["step"]).split(" ", 1)[0]) if d.get("step") else None
        e = by_step.get(step_no)
        if e is None or d["kind"] not in e["kinds"]:
            problems.append(f"{name}: unexplained {d['severity']} difference at step {d['step']}: {d['kind']} {d['detail']}")
        else:
            accepted.append({"step": d["step"], "kind": d["kind"], "fix": e["fix"], "harness": d["severity"]})
    steps = {s["index"]: s for s in record["steps"]}
    for e in exp:
        s = steps.get(e["step"])
        if s is None:
            problems.append(f"{name}: expectation for missing step {e['step']}")
            continue
        for p, want in e.get("expect", []):
            got = get_path(s, p)
            if got != want:
                problems.append(f"{name} step {e['step']} ({e['fix']}): {'.'.join(map(str, p))} = {got!r}, expected {want!r}")
        t = topics(s)
        for topic in e.get("events_include", []):
            if topic not in t:
                problems.append(f"{name} step {e['step']} ({e['fix']}): event {topic} missing from {t}")
        for topic in e.get("events_exclude", []):
            if topic in t:
                problems.append(f"{name} step {e['step']} ({e['fix']}): unexpected event {topic}")
    return problems, accepted, len(exp)


def load_harness(path: Path):
    spec = importlib.util.spec_from_file_location("core_replay", path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules["core_replay"] = mod
    spec.loader.exec_module(mod)
    return mod


def run_extra(harness_path: Path, target_cfg: dict, out: Path):
    mod = load_harness(harness_path)
    c0_wire = mod.load_wire()
    mod.load_wire = lambda: c0_wire  # body_ref bodies stay the C0 node wire
    mod.SCENARIO_DIR = SCENARIOS
    results = {}
    out.mkdir(parents=True, exist_ok=True)
    for scenario in mod.load_scenarios():
        record, _hits = mod.run_scenario(mod.HttpTarget(target_cfg), scenario)
        (out / f"{scenario['name']}.json").write_text(mod.dump(record))
        failed = [f"{s['index']} {s['name']}" for s in record["steps"] if s.get("expect_ok") is False]
        results[scenario["name"]] = {"steps": len(record["steps"]), "failed": failed}
    return results


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--harness", type=Path, required=True, help="path to tools/controller_migration/core_replay.py")
    ap.add_argument("--target-config", type=Path, default=TARGET)
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()

    c0_out = args.out / "c0"
    proc = subprocess.run(
        [sys.executable, str(args.harness), "--target-config", str(args.target_config), "--out", str(c0_out)],
        capture_output=True, text=True,
    )
    sys.stdout.write(proc.stdout)
    comparison = json.loads((c0_out / "comparison.json").read_text())
    problems = []
    summary = {}
    for name in GATE + REPORTED:
        diffs = comparison.get(name, [])
        record = json.loads((c0_out / f"{name}.json").read_text())
        if name in REPORTED:
            summary[name] = {"judged": False, "differences": [
                {"step": d["step"], "kind": d["kind"], "detail": d["detail"], "harness": d["severity"]} for d in diffs]}
            continue
        p, accepted, n_exp = check_expectations(name, record, diffs)
        problems += p
        summary[name] = {"judged": True, "steps": len(record["steps"]), "differences": len(diffs),
                         "accepted_dfix": accepted, "expectations_checked": n_exp, "problems": p}
    for k, v in comparison.items():
        if k.startswith("_"):
            problems.append(f"harness: {v}")

    extra = run_extra(args.harness, json.loads(args.target_config.read_text()), args.out / "c2")
    for name, r in extra.items():
        for f in r["failed"]:
            problems.append(f"{name}: expectation failed at step {f}")
    summary["_c2_dfix_scenarios"] = extra
    summary["_problems"] = problems
    (args.out / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")

    print("\nscenario                     steps  diffs  D-fix-accepted  expectations  result")
    for name in GATE:
        s = summary[name]
        fixes = sorted({a["fix"] for a in s["accepted_dfix"]})
        print(f"  {name:<27} {s['steps']:>5}  {s['differences']:>5}  {','.join(fixes) or '-':<14}  "
              f"{s['expectations_checked']:>12}  {'ok' if not s['problems'] else 'FAIL'}")
    for name in REPORTED:
        print(f"  {name:<27} not judged: {len(summary[name]['differences'])} difference(s) on routes outside C2")
    for name, r in extra.items():
        print(f"  {name:<27} {r['steps']:>5}  candidate-only  {'ok' if not r['failed'] else 'FAIL'}")
    for p in problems:
        print("PROBLEM:", p)
    print(f"gate: {'PASS' if not problems else 'FAIL'} ({len(problems)} problem(s)); summary in {args.out / 'summary.json'}")
    return 0 if not problems else 1


if __name__ == "__main__":
    raise SystemExit(main())
