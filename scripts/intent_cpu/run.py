"""Run the draw.io DAG. Serialize CPU measurements to avoid competing loads."""

import graphlib
import json
import os
import statistics
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path
from time import perf_counter

from grammar import ACTIONS, build, query
from weights import PACKS, fetch

os.chdir(Path(__file__).resolve().parent)
sys.path.insert(0, str(Path("../../controller").resolve()))
from routing.intent import BUILTIN_INTENTS


def schedule():
    xml = ET.parse("benchmark.drawio")
    deps = {c.get("id"): set() for c in xml.findall('.//mxCell[@vertex="1"]')}
    for edge in xml.findall('.//mxCell[@edge="1"]'):
        deps[edge.get("target")].add(edge.get("source"))
    branches = {"ocelot", "minilm", *PACKS}
    if deps != {
        "fixtures": set(),
        **{k: {"fixtures"} for k in branches},
        "score": branches,
        "report": {"score"},
    }:
        raise ValueError("DAG must cover all benchmark branches")
    return list(graphlib.TopologicalSorter(deps).static_order())


def complete(moves):
    # Host contract: reject partial or ambiguous multi-device proposals atomically.
    if any(len(options) != 1 for options in moves.values()):
        return {}
    return {device: options[0] for device, options in moves.items()}


def score(rows, cases, lexical=False, scoped=False):
    graph = build(scoped)
    assert len(rows) == len(cases)
    for row, (text, expected, *blocked) in zip(rows, cases):
        answers = row.get("answers")
        start = perf_counter()
        moves = query(graph, text, blocked[0] if blocked else None, answers, scoped)
        proposal = complete(moves)
        elapsed = (perf_counter() - start) * 1000
        raw = (
            proposal
            if lexical
            else {k: v[0] for k, v in answers.items() if v[0] != "none"}
        )
        row.update(
            raw=raw, proposal=proposal, moves=moves, grammar_ms=round(elapsed, 4)
        )
        for key, result in [("raw", raw), ("proposal", proposal)]:
            row[key + "_exact"] = result == expected
            row[key + "_extra_hid"] = any(
                action in ("control", "desktop")
                and expected.get(d) not in ("control", "desktop")
                for d, action in result.items()
            )


def report(runs, cases):
    lines = [
        "| Branch | Raw exact | After grammar | Required routes exact | Extra HID raw → final | Warm median ms | Peak MiB |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    for name, run in runs.items():
        rows = run["rows"]

        def count(key, rows=rows):
            return sum(r[key] for r in rows)

        positive = [r for r, case in zip(rows, cases) if case[1]]
        ms = [r.get("ms", 0) + r["grammar_ms"] for r in rows[1:] if r["moves"]]
        lines.append(
            f"| {name} | {count('raw_exact')}/{len(rows)} | {count('proposal_exact')}/{len(rows)} | {sum(r['proposal_exact'] for r in positive)}/{len(positive)} | {count('raw_extra_hid')} → {count('proposal_extra_hid')} | {statistics.median(ms):.3f} | {run.get('peak_mib', '—')} |"
        )
    return "\n".join(lines) + "\n"


def main():
    runs = {}
    order = schedule()
    for node in order:
        print(node, flush=True)
        if node == "fixtures":
            cases = json.loads(Path("cases.json").read_text())
            catalog = {
                a: {"name": a, "description": BUILTIN_INTENTS[a].description}
                for a in ACTIONS
            }
            for _, expected, *_ in cases:
                assert set(expected.values()) <= catalog.keys()
        elif node == "ocelot":
            runs[node] = {"rows": [{} for _ in cases]}
            score(runs[node]["rows"], cases, True)
        elif node == "minilm":
            subprocess.run(
                ["npm", "run", "verify:intent-assets"],
                cwd="../../controller/ui",
                check=True,
            )
            runs[node] = json.loads(
                subprocess.check_output(
                    ["node", "minilm.cjs"], input=json.dumps(catalog), text=True
                )
            )
        elif node in PACKS:
            fetch(node)
            env = dict(
                os.environ,
                OMP_NUM_THREADS="4",
                HF_HUB_OFFLINE="1",
                CUDA_VISIBLE_DEVICES="",
            )
            runs[node] = json.loads(
                subprocess.check_output(
                    [os.environ["MODEL_PYTHON"], "models.py", node], env=env, text=True
                )
            )
        elif node == "score":
            for name, run in runs.items():
                if name != "ocelot":
                    score(run["rows"], cases)
            # Offline replay: never use the expected labels to select a provider.
            rows = []
            for first, second in zip(runs["gliner"]["rows"], runs["kai"]["rows"]):
                escalate = bool(first["moves"]) and not first["proposal"]
                rows.append(
                    {
                        "answers": (second if escalate else first)["answers"],
                        "escalate": escalate,
                        "ms": first["ms"]
                        + (second["ms"] + first["grammar_ms"] if escalate else 0),
                    }
                )
            score(rows, cases)
            runs["gliner+kai replay"] = {"rows": rows}
            # Post-hoc comparison, using the original model answers unchanged.
            for name in ("ocelot", "gliner", "kai"):
                rows = [r.copy() for r in runs[name]["rows"]]
                score(rows, cases, name == "ocelot", scoped=True)
                runs[name + " scoped"] = {"rows": rows}
            rows = []
            for first, second in zip(
                runs["ocelot scoped"]["rows"], runs["gliner scoped"]["rows"]
            ):
                escalate = bool(first["moves"]) and not first["proposal"]
                choice = (second if escalate else first).copy()
                choice.update(
                    escalate=escalate,
                    ms=second["ms"] + first["grammar_ms"] if escalate else 0,
                )
                rows.append(choice)
            runs["scoped lexical+gliner replay"] = {"rows": rows}
        elif node == "report":
            table = report(runs, cases)
            print(table)
            Path("results.json").write_text(
                json.dumps(
                    {"order": order, "packs": PACKS, "cases": cases, "runs": runs},
                    indent=2,
                )
                + "\n"
            )
            Path("results.md").write_text(table)


if __name__ == "__main__":
    main()
