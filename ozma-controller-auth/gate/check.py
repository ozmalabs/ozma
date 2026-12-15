#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""C1 gate verdict over the C0 harness output (run by run_gate.sh).

    check.py --gate DIR --expected expected-differences.json --baseline BASELINE_DIR [--report FILE]

``DIR/edge`` holds the records and ``comparison.json`` the C0 harness wrote
for ozma-controller --core-auth, ``DIR/direct`` the same for the Python app
served directly. The gate passes when:

* every difference the harness reports for the edge run (severity
  ``error`` or ``known-defect``) is listed in the expected file, as an
  allowed difference (A1-A8 with a reason) or as a D3/D6/D11 fix;
* every listed difference occurs, with the listed baseline and core values;
* the direct run has no difference that the edge run does not also show
  and the expected file does not explain (a transport effect would show
  there first).
"""
import argparse
import copy
import json
import sys
from pathlib import Path


def load(path):
    return json.loads(Path(path).read_text())


def step_name(label):
    return label.split(" ", 1)[1] if label and " " in label else label


def diffs(run_dir):
    comp = load(run_dir / "comparison.json")
    out = []
    for scenario, items in comp.items():
        for d in items:
            out.append({"scenario": scenario, "step": step_name(d.get("step")), "kind": d["kind"],
                        "detail": d.get("detail", ""), "severity": d["severity"], "defect": d.get("defect")})
    return out


def find_step(record, name):
    return next((s for s in record["steps"] if s["name"] == name), None)


def at(obj, path):
    for k in path:
        if isinstance(obj, dict):
            obj = obj.get(k)
        elif isinstance(obj, list) and isinstance(k, int) and k < len(obj):
            obj = obj[k]
        else:
            return None
    return obj


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--gate", type=Path, required=True)
    ap.add_argument("--expected", type=Path, required=True)
    ap.add_argument("--baseline", type=Path, required=True)
    ap.add_argument("--report", type=Path)
    args = ap.parse_args()

    expected = load(args.expected)["differences"]
    edge = diffs(args.gate / "edge")
    direct = diffs(args.gate / "direct")
    problems = []
    lines = ["# C1 gate report", ""]

    def key(d):
        return (d["scenario"], d["step"], d["kind"])

    exp_by_key = {key(e): e for e in expected if e["kind"] != "check"}
    for d in edge:
        e = exp_by_key.get(key(d))
        if e is None:
            problems.append(f"edge: unexplained difference {d}")
            continue
        if d["kind"] == "status" and d["detail"] != f"{e['python']} != {e['core']}":
            problems.append(f"edge: {key(d)} is {d['detail']}, expected {e['python']} != {e['core']}")
    seen = {key(d) for d in edge}
    for e in expected:
        if e["kind"] != "check" and key(e) not in seen:
            problems.append(f"expected difference did not occur: {key(e)}")
            continue
        rec = load(args.gate / "edge" / f"{e['scenario']}.json")
        base = load(args.baseline / f"{e['scenario']}.json")
        cs, bs = find_step(rec, e["step"]), find_step(base, e["step"])
        path = e.get("path", ["response", "status"])
        got = (at(bs, path), at(cs, path))
        if got != (e["python"], e["core"]):
            problems.append(f"{key(e)} at {path}: baseline/core {got}, expected {(e['python'], e['core'])}")
        if e["kind"] in ("body", "state"):
            # Nothing else may differ: put the baseline value at the path and compare.
            section = "response" if e["kind"] == "body" else "state"
            patched = copy.deepcopy(cs[section])
            target = patched
            for k in path[1:-1]:
                target = target[k]
            target[path[-1]] = at(bs, path)
            if patched != bs[section]:
                problems.append(f"{key(e)}: {section} differs beyond {path}")
    for d in direct:
        if key(d) not in seen and key(d) not in exp_by_key:
            problems.append(f"direct: difference not seen through the edge: {d}")

    def table(title, items):
        lines.extend([f"## {title}", "", "| scenario | step | kind | detail | severity |", "|---|---|---|---|---|"])
        for d in items:
            lines.append(f"| {d['scenario']} | {d['step']} | {d['kind']} | {d['detail']} | {d['severity']} |")
        if not items:
            lines.append("| (none) | | | | |")
        lines.append("")

    table("Differences through the edge (--core-auth)", edge)
    table("Differences of the direct Python reference over HTTP", direct)
    lines.extend(["## Expected differences", "", "| scenario | step | class | baseline | core | why |", "|---|---|---|---|---|---|"])
    for e in expected:
        cls = e.get("fix") or e.get("allowed")
        lines.append(f"| {e['scenario']} | {e['step']} | {cls} | {e.get('python', '')} | {e.get('core', '')} | {e['why']} |")
    lines.append("")
    for scenario in sorted({p.stem for p in (args.gate / "edge").glob("*.json") if p.stem != "comparison"}):
        rec = load(args.gate / "edge" / f"{scenario}.json")
        failed = [s["index"] for s in rec["steps"] if s.get("expect_ok") is False]
        lines.append(f"- {scenario}: {len(rec['steps'])} steps; scenario expectations not met at steps {failed or 'none'}")
    lines.append("")
    lines.append("GATE " + ("PASS" if not problems else "FAIL"))
    for p in problems:
        lines.append(f"- {p}")
    text = "\n".join(lines) + "\n"
    if args.report:
        args.report.write_text(text)
    print(text)
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
