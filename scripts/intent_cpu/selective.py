"""Measure actual conditional inference in an isolated process per precision."""

import json
import math
import os
import re
import resource
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path
from time import perf_counter

from grammar import DEVICES, build, query
from models import LABELS
from run import complete, schedule
from weights import fetch

SPLITS = {"cases": DEVICES, "validation": ("Cedar", "Iris")}


def clean(text):
    return re.sub(r"[,.!?;:]", " ", text.lower().replace("’", "'"))


def measure(precision):
    start = perf_counter()
    import torch
    from gliner2 import AutoExtractor

    root = fetch("gliner")
    model = AutoExtractor.from_pretrained(str(root), map_location="cpu").eval()
    if precision == "int8":
        torch.ao.quantization.quantize_dynamic(model, {torch.nn.Linear}, inplace=True)
    loaded = perf_counter() - start
    with tempfile.TemporaryFile() as f:
        torch.save(model.state_dict(), f)
        size = f.tell()
    report = {
        "load_and_verify_ms": round(loaded * 1000),
        "state_bytes": size,
        "splits": {},
    }
    for split, devices in SPLITS.items():
        rows = []
        old = build(scoped=True)
        new = build(scoped=True, compose=True)
        guarded = build(scoped=True, compose=True, guard=True)
        for text, expected, *blocked in json.loads(Path(split + ".json").read_text()):
            unavailable = next(iter(blocked), None)
            words = clean(text)
            baseline = complete(query(old, words, unavailable, None, True, devices))
            start = perf_counter()
            moves = query(new, words, unavailable, None, True, devices)
            lexical = complete(moves)
            output = lexical
            answers = {}
            if moves and not lexical:
                for device in moves:
                    task = "operation for " + device
                    label = model.classify_text(text, {task: list(LABELS.values())})[
                        task
                    ]
                    answers[device] = [
                        {v: k for k, v in LABELS.items()}.get(label, "none")
                    ]
                output = complete(
                    query(new, words, unavailable, answers, True, devices)
                )
            elapsed = (perf_counter() - start) * 1000
            checked = complete(
                query(guarded, words, unavailable, answers or None, True, devices)
            )
            rows.append(
                {
                    "text": text,
                    "expected": expected,
                    "baseline": baseline,
                    "lexical": lexical,
                    "answers": answers,
                    "output": output,
                    "guarded": checked,
                    "ms": round(elapsed, 4),
                }
            )
        report["splits"][split] = rows
    report["peak_mib"] = round(
        resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024
    )
    return report


def summarize(rows):
    called = [row for row in rows if row["answers"]]
    times = sorted(row["ms"] for row in rows)
    summary = {
        key: sum(r[key] == r["expected"] for r in rows)
        for key in ("baseline", "lexical", "output", "guarded")
    }
    summary["guarded_extra_hid"] = sum(
        any(
            a in ("desktop", "control")
            and r["expected"].get(d) not in ("desktop", "control")
            for d, a in r["guarded"].items()
        )
        for r in rows
    )
    summary.update(
        requests=len(rows),
        escalations=len(called),
        calls=sum(len(r["answers"]) for r in called),
        mean_ms=round(statistics.mean(times), 2),
        p95_ms=times[math.ceil(0.95 * len(times)) - 1],
        extra_hid=sum(
            any(
                a in ("desktop", "control")
                and r["expected"].get(d) not in ("desktop", "control")
                for d, a in r["output"].items()
            )
            for r in rows
        ),
    )
    return summary


if __name__ == "__main__":
    if len(sys.argv) > 1:
        print(json.dumps(measure(sys.argv[1])))
    else:
        schedule()
        reports = {}
        for mode in ("fp32", "int8"):
            env = dict(
                os.environ,
                HF_HUB_OFFLINE="1",
                OMP_NUM_THREADS="4",
                CUDA_VISIBLE_DEVICES="",
            )
            data = json.loads(
                subprocess.check_output([sys.executable, __file__, mode], env=env)
            )
            data["summary"] = {s: summarize(rows) for s, rows in data["splits"].items()}
            reports[mode] = data
            print(mode, data["state_bytes"], data["peak_mib"], data["summary"])
        Path("selective.json").write_text(json.dumps(reports, indent=2) + "\n")
