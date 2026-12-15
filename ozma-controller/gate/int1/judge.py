#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""INT-1 replay verdict over the C0 harness output (run by run_replay.sh).

    judge.py extra --harness core_replay.py --target-config T --scenarios DIR --out OUT
    judge.py judge --gate DIR --baseline BASELINE --c2c3 EXPECTATIONS_DIR --c1 C1.json --int1 INT1.json [--report FILE]

``extra`` runs the C2/C3 candidate-only scenarios
(``ozma-controller-core/replay/scenarios``) through the harness's own
``run_scenario`` against the integrated binary, as C2's ``run_candidate.py``
does, and writes one record per scenario.

``judge`` passes when, for every C0 scenario 01-16 (all judged):

* every difference the harness reports for the edge run (severity
  ``error`` or ``known-defect``) is explained by exactly one source:
  - C2/C3's expectation file ``<scenario>.json`` (by step number and kind,
    with the D-fix), whose ``expect`` values and ``events_include`` /
    ``events_exclude`` topics are then checked on the candidate record
    (``run_candidate.check_expectations``'s rule);
  - C1's ``expected-differences.json`` (09, 10, 14: by step name and kind,
    with the baseline and core values);
  - INT-1's ``expected-differences.json``: differences that only the
    integration produces (a core route meeting a C1 rule, or the reverse),
    each with its D-fix or allowed difference (A1-A8) and the values;
* every C1 and INT-1 entry occurs with the listed values, and for ``body``
  and ``state`` entries nothing else in that section differs;
* every C2/C3 expectation's checks hold (whether or not the step differs);
* the direct run (the Python app over HTTP, no core) has no difference that
  the edge run does not also show and no source explains;
* every ``expect`` of the candidate-only scenarios holds, except steps
  listed in INT-1's ``unsupported_extra`` (an internal op the integrated
  binary has no equivalent for), which are reported.
"""
import argparse
import copy
import importlib.util
import json
import sys
from pathlib import Path

C1_SCENARIOS = {"09-users-scopes", "10-auth-disabled", "14-status-events"}
ALL = [
    "01-register-profiles", "02-reregister", "03-heartbeat", "04-focus", "05-scenario-focus",
    "06-node-token-auth", "07-node-token-open", "08-token-fallback", "09-users-scopes", "10-auth-disabled",
    "11-restart-recovery", "12-node-removal", "13-node-removal-auth", "14-status-events", "15-node-fields",
    "16-node-sessions-errors",
]


def load(path):
    return json.loads(Path(path).read_text())


def step_no(label):
    return int(str(label).split(" ", 1)[0]) if label and str(label).split(" ", 1)[0].isdigit() else None


def step_name(label):
    return label.split(" ", 1)[1] if label and " " in label else label


def at(obj, path):
    for k in path:
        if isinstance(obj, dict):
            obj = obj.get(k)
        elif isinstance(obj, list) and isinstance(k, int) and k < len(obj):
            obj = obj[k]
        elif isinstance(obj, list) and isinstance(k, str) and k.isdigit() and int(k) < len(obj):
            obj = obj[int(k)]
        else:
            return None
    return obj


def topics(step):
    return [e.get("type") for e in (step.get("events") or [])]


def diffs(run_dir):
    comp = load(run_dir / "comparison.json")
    out, harness = [], []
    for scenario, items in comp.items():
        if scenario.startswith("_"):
            harness.append(f"{scenario}: {items}")
            continue
        for d in items:
            out.append({"scenario": scenario, "label": d.get("step"), "step": step_name(d.get("step")),
                        "no": step_no(d.get("step")), "kind": d["kind"], "detail": d.get("detail", ""),
                        "severity": d["severity"], "defect": d.get("defect")})
    return out, harness


def find_step(record, name):
    return next((s for s in record["steps"] if s["name"] == name), None)


def check_listed(entry, gate, baseline, problems):
    """A C1-format entry: values at path, and nothing else differs in its section."""
    key = (entry["scenario"], entry["step"], entry["kind"])
    rec = load(gate / "edge" / f"{entry['scenario']}.json")
    base = load(baseline / f"{entry['scenario']}.json")
    cs, bs = find_step(rec, entry["step"]), find_step(base, entry["step"])
    if cs is None or bs is None:
        problems.append(f"{key}: step missing (baseline {bs is not None}, candidate {cs is not None})")
        return
    path = entry.get("path", ["response", "status"])
    got = (at(bs, path), at(cs, path))
    if got != (entry["python"], entry["core"]):
        problems.append(f"{key} at {path}: baseline/core {got}, expected {(entry['python'], entry['core'])}")
    if entry["kind"] in ("body", "state") and len(path) > 1:
        section = "response" if entry["kind"] == "body" else "state"
        patched = copy.deepcopy(cs[section])
        target = patched
        for k in path[1:-1]:
            target = target[k] if isinstance(target, dict) else target[int(k)]
        if isinstance(target, dict):
            target[path[-1]] = at(bs, path)
        else:
            target[int(path[-1])] = at(bs, path)
        others = [e for e in entry.get("_siblings", [])]
        for o in others:
            t = patched
            for k in o["path"][1:-1]:
                t = t[k] if isinstance(t, dict) else t[int(k)]
            if isinstance(t, dict):
                t[o["path"][-1]] = at(bs, o["path"])
            else:
                t[int(o["path"][-1])] = at(bs, o["path"])
        if patched != bs[section]:
            problems.append(f"{key}: {section} differs beyond the listed paths")


def c2c3_checks(name, record, exp_dir, problems):
    path = exp_dir / f"{name}.json"
    exp = load(path)["steps"] if path.exists() else []
    steps = {s["index"]: s for s in record["steps"]}
    for e in exp:
        s = steps.get(e["step"])
        if s is None:
            problems.append(f"{name}: C2/C3 expectation for missing step {e['step']}")
            continue
        for p, want in e.get("expect", []):
            got = at(s, p)
            if got != want:
                problems.append(f"{name} step {e['step']} ({e['fix']}): {'.'.join(map(str, p))} = {got!r}, expected {want!r}")
        t = topics(s)
        for topic in e.get("events_include", []):
            if topic not in t:
                problems.append(f"{name} step {e['step']} ({e['fix']}): event {topic} missing from {t}")
        for topic in e.get("events_exclude", []):
            if topic in t:
                problems.append(f"{name} step {e['step']} ({e['fix']}): unexpected event {topic}")
    return {e["step"]: e for e in exp}


def load_harness(path):
    spec = importlib.util.spec_from_file_location("core_replay", path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules["core_replay"] = mod
    spec.loader.exec_module(mod)
    return mod


def cmd_extra(args):
    mod = load_harness(args.harness)
    c0_wire = mod.load_wire()
    mod.load_wire = lambda: c0_wire
    mod.SCENARIO_DIR = args.scenarios
    target_cfg = load(args.target_config)
    args.out.mkdir(parents=True, exist_ok=True)
    results = {}
    for scenario in mod.load_scenarios():
        record, _hits = mod.run_scenario(mod.HttpTarget(target_cfg), scenario)
        (args.out / f"{scenario['name']}.json").write_text(mod.dump(record))
        failed = [f"{s['index']} {s['name']}" for s in record["steps"] if s.get("expect_ok") is False]
        results[scenario["name"]] = {"steps": len(record["steps"]), "failed": failed}
    (args.out / "summary.json").write_text(json.dumps(results, indent=2) + "\n")
    print(json.dumps(results, indent=2))
    return 0


def cmd_judge(args):
    c1 = load(args.c1)["differences"]
    int1_doc = load(args.int1)
    int1 = int1_doc["differences"]
    unsupported = {(u["scenario"], u["step"]) for u in int1_doc.get("unsupported_extra", [])}
    edge, edge_harness = diffs(args.gate / "edge")
    direct, direct_harness = diffs(args.gate / "direct")
    problems = [f"harness (edge): {h}" for h in edge_harness]
    lines = ["# INT-1 C0 replay report", ""]

    def key(d):
        return (d["scenario"], d["step"], d["kind"])

    listed = [e for e in c1 if e["scenario"] in C1_SCENARIOS] + int1
    by_key = {}
    for e in listed:
        if e["kind"] != "check":
            by_key.setdefault(key(e), []).append(e)
    for es in by_key.values():
        for e in es:
            e["_siblings"] = [o for o in es if o is not e and "path" in o]
    accepted = []
    c2c3_by_scenario = {}
    for name in ALL:
        rec_path = args.gate / "edge" / f"{name}.json"
        if not rec_path.exists():
            problems.append(f"{name}: no edge record")
            continue
        c2c3_by_scenario[name] = c2c3_checks(name, load(rec_path), args.c2c3, problems)
    for d in edge:
        if d["scenario"] not in ALL:
            continue
        sources = []
        exp = c2c3_by_scenario.get(d["scenario"], {}).get(d["no"])
        if exp is not None and d["kind"] in exp["kinds"]:
            sources.append(("C2/C3", exp["fix"]))
        for e in by_key.get(key(d), []):
            src = "C1" if e in c1 else "INT-1"
            sources.append((src, e.get("fix") or e.get("allowed")))
        if not sources:
            problems.append(f"edge: unexplained {d['severity']} difference {d['scenario']} step {d['label']}: {d['kind']} {d['detail']}")
            continue
        accepted.append({**d, "sources": sources})
    seen = {key(d) for d in edge}
    for e in listed:
        if e["kind"] != "check" and key(e) not in seen:
            problems.append(f"listed difference did not occur: {key(e)} ({e.get('fix') or e.get('allowed')})")
            continue
        check_listed(e, args.gate, args.baseline, problems)
    explained = {key(d) for d in accepted}
    for d in direct:
        if key(d) not in seen and key(d) not in by_key:
            problems.append(f"direct: difference not seen through the edge: {d}")

    extra_summary = {}
    extra_dir = args.gate / "extra"
    if (extra_dir / "summary.json").exists():
        extra_summary = load(extra_dir / "summary.json")
        for name, r in extra_summary.items():
            for f in r["failed"]:
                n = step_no(f)
                if (name, n) in unsupported:
                    continue
                problems.append(f"candidate-only {name}: expectation failed at step {f}")
    else:
        problems.append("candidate-only scenarios did not run")

    lines += ["## Scenarios (all judged)", "", "| scenario | steps | differences | explained by | expect not met |", "|---|---|---|---|---|"]
    for name in ALL:
        rec_path = args.gate / "edge" / f"{name}.json"
        if not rec_path.exists():
            lines.append(f"| {name} | missing | | | |")
            continue
        rec = load(rec_path)
        mine = [d for d in accepted if d["scenario"] == name]
        srcs = sorted({f"{s} {f}" for d in mine for s, f in d["sources"]})
        failed = [s["index"] for s in rec["steps"] if s.get("expect_ok") is False]
        total = len([d for d in edge if d["scenario"] == name])
        lines.append(f"| {name} | {len(rec['steps'])} | {total} | {', '.join(srcs) or '-'} | {failed or '-'} |")
    lines += ["", "## Differences through the integrated binary", "", "| scenario | step | kind | detail | severity | explained by |", "|---|---|---|---|---|---|"]
    for d in accepted:
        src = "; ".join(f"{s} {f}" for s, f in d["sources"])
        lines.append(f"| {d['scenario']} | {d['label']} | {d['kind']} | {d['detail'][:160]} | {d['severity']} | {src} |")
    lines += ["", "## Differences of the direct Python reference over HTTP", "", "| scenario | step | kind | detail |", "|---|---|---|---|"]
    for d in direct:
        lines.append(f"| {d['scenario']} | {d['label']} | {d['kind']} | {d['detail'][:160]} |")
    if not direct:
        lines.append("| (none) | | | |")
    lines += ["", "## INT-1 expected differences", "", "| scenario | step | kind | class | baseline | core | why |", "|---|---|---|---|---|---|---|"]
    for e in int1:
        lines.append(f"| {e['scenario']} | {e['step']} | {e['kind']} | {e.get('fix') or e.get('allowed')} | {e.get('python', '')} | {e.get('core', '')} | {e['why']} |")
    lines += ["", "## Candidate-only C2/C3 scenarios", "", "| scenario | steps | expect not met | unsupported here |", "|---|---|---|---|"]
    for name, r in extra_summary.items():
        uns = [f for f in r["failed"] if (name, step_no(f)) in unsupported]
        bad = [f for f in r["failed"] if (name, step_no(f)) not in unsupported]
        lines.append(f"| {name} | {r['steps']} | {bad or '-'} | {uns or '-'} |")
    lines += ["", "GATE " + ("PASS" if not problems else "FAIL")]
    lines += [f"- {p}" for p in problems]
    text = "\n".join(lines) + "\n"
    if args.report:
        args.report.write_text(text)
    print(text)
    return 0 if not problems else 1


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    e = sub.add_parser("extra")
    e.add_argument("--harness", type=Path, required=True)
    e.add_argument("--target-config", type=Path, required=True)
    e.add_argument("--scenarios", type=Path, required=True)
    e.add_argument("--out", type=Path, required=True)
    j = sub.add_parser("judge")
    j.add_argument("--gate", type=Path, required=True)
    j.add_argument("--baseline", type=Path, required=True)
    j.add_argument("--c2c3", type=Path, required=True)
    j.add_argument("--c1", type=Path, required=True)
    j.add_argument("--int1", type=Path, required=True)
    j.add_argument("--report", type=Path)
    args = ap.parse_args()
    return cmd_extra(args) if args.cmd == "extra" else cmd_judge(args)


if __name__ == "__main__":
    sys.exit(main())
