"""Check exported models against PyTorch and compare whole requests with clauses."""

import json
import re
import resource
import statistics
import subprocess
import sys
from pathlib import Path
from time import perf_counter

from edge import PACK, Edge, encode
from grammar import build, query
from run import complete
from selective import SPLITS, clean


def propose(predict, text, devices, blocked, split):
    # The host requires an unambiguous binding for every explicit clause.
    # Keep coordinated terms such as 'keyboard and mouse' in one clause.
    words = " ".join(clean(text).split())
    chunks = [words]
    if split:
        chunks = re.split(
            r" while | then | and (?=(?:control|watch|monitor|send|use|show|open|observe)\b)",
            words,
        )
    graph = build(scoped=True, compose=True, guard=True, clauses=split)
    proposal = {}
    calls = []
    for chunk in chunks:
        moves = query(graph, chunk, blocked, None, True, devices)
        if not moves or proposal.keys() & moves.keys():
            return {}, calls
        result = complete(moves)
        if not result:
            answers = {}
            for d in moves:
                label, _ = predict(chunk if split else text, d)
                calls.append([chunk, d, label])
                answers[d] = [label]
            result = complete(query(graph, chunk, blocked, answers, True, devices))
        if not result:
            return {}, calls
        proposal.update(result)
    return proposal, calls


def bench(variant):
    start = perf_counter()
    model = Edge(variant)
    load = round(1000 * (perf_counter() - start))
    import numpy as np

    differences = []
    errors = []
    feeds = []
    refs = json.loads((PACK / "reference.json").read_text())
    for text, device, expected, confidence in refs:
        label, logits = model.predict(text, device)
        if label != expected:
            differences.append([text, device, expected, label])
        errors.append(abs(float(1 / np.exp(logits - logits.max()).sum()) - confidence))
        feeds.append([*encode(model.tok, text, device), logits.tolist()])
    (PACK / f"{variant}.feeds.json").write_text(json.dumps(feeds))
    if variant == "fp32" and (differences or max(errors) > 0.001):
        raise ValueError((differences, max(errors)))
    runs = {}
    for split, devices in {**SPLITS, "transfer": ("Birch", "Maple")}.items():
        cases = json.loads(Path(split + ".json").read_text())
        for clauses in (False, True):
            rows = []
            for text, expected, *blocked in cases:
                start = perf_counter()
                result, calls = propose(
                    model.predict, text, devices, next(iter(blocked), None), clauses
                )
                elapsed = round(1000 * (perf_counter() - start), 3)
                extra = any(
                    a in ("control", "desktop")
                    and expected.get(d) not in ("control", "desktop")
                    for d, a in result.items()
                )
                rows.append(
                    {
                        "text": text,
                        "output": result,
                        "calls": calls,
                        "exact": result == expected,
                        "extra_hid": extra,
                        "ms": elapsed,
                    }
                )
            runs[split + ("_clauses" if clauses else "")] = {
                "exact": sum(r["exact"] for r in rows),
                "extra_hid": sum(r["extra_hid"] for r in rows),
                "mean_ms": round(statistics.mean(r["ms"] for r in rows), 2),
                "calls": sum(len(r["calls"]) for r in rows),
                "rows": rows,
            }
    assert "torch" not in sys.modules
    return {
        "load_ms": load,
        "peak_mib": round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024),
        "bytes": (PACK / f"{variant}.onnx").stat().st_size,
        "references": len(refs),
        "changes": differences,
        "max_confidence_delta": max(errors),
        "runs": runs,
    }


if __name__ == "__main__":
    if len(sys.argv) > 1:
        print(json.dumps(bench(sys.argv[1])))
    else:
        results = {}
        for v in ("fp32", "int8", "embed", "half", "compact"):
            data = json.loads(subprocess.check_output([sys.executable, __file__, v]))
            results[v] = data
            print(
                v,
                data["load_ms"],
                data["peak_mib"],
                len(data["changes"]),
                data["max_confidence_delta"],
            )
            for k, r in data["runs"].items():
                print(k, r["exact"], r["extra_hid"], r["mean_ms"], r["calls"])
            data["wasm"] = json.loads(
                subprocess.check_output(["node", "edge_wasm.cjs", str(PACK), v])
            )
            print(data["wasm"])
        Path("edge_results.json").write_text(json.dumps(results, indent=2) + "\n")
