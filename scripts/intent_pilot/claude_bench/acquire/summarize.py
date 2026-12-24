"""Summarize matched full-suite measurements and check coverage invariants."""

import itertools
import json
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent


def paired(rows, control, arm, metric, extra_ms=0):
    savings = [p[control][metric] - p[arm][metric] - extra_ms / 1000 for p in rows]
    return {
        "wins": sum(s > 0 for s in savings),
        "median_saved_s": round(median(savings), 5),
        "min_saved_s": round(min(savings), 5),
        "median_pct": round(
            100
            * median(
                s / p[control][metric] for p, s in zip(rows, savings, strict=True)
            ),
            2,
        ),
    }


def main():
    data = json.loads((HERE / "report.json").read_bytes())
    base = json.loads((HERE.parent / "baseline.json").read_bytes())
    for key in ("identity_sha256", "binary_sha256", "revision"):
        if data[key] != base[key]:
            raise ValueError(key)
    rows = data["pairs"]
    arms = ("original", "diff", "auto")
    if sorted(tuple(p) for p in rows) != sorted(itertools.permutations(arms)):
        raise ValueError("unbalanced trial order")
    result = {}
    for arm in arms:
        for p in rows:
            r = p[arm]
            if r["passed"] != 772 or r["mods"].keys() != base["identities"].keys():
                raise ValueError("coverage")
            for name, m in r["mods"].items():
                if m["exit"] or m["passed"] != len(base["identities"][name]):
                    raise ValueError(name)
        result[arm] = {
            k: round(median(p[arm][k] for p in rows), 5)
            for k in ("wall_s", "cpu_s", "stage_ms")
        }
        result[arm]["mod_wall_s"] = {
            m: round(median(p[arm]["mods"][m]["wall_s"] for p in rows), 5)
            for m in base["identities"]
        }
    result["comparisons"] = {
        control: {k: paired(rows, control, "auto", k) for k in ("wall_s", "cpu_s")}
        for control in arms[:2]
    }
    result["acquisition"] = {}
    for label, ms in [
        ("cold", data["cold_ms"]),
        ("restart", data["restart_ms"]),
        ("warm", median(data["warm_ms"])),
    ]:
        result["acquisition"][label] = {
            "ms": ms,
            "selected": data["selection"][label]["selected"],
            **paired(
                rows, "original", "auto", "wall_s", ms + result["auto"]["stage_ms"]
            ),
        }
    print(json.dumps(result, indent=2))
    (HERE / "summary.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
