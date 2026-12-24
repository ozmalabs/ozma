"""Compare only the shared, verified prefix of two continuous PTY runs."""

import json
from pathlib import Path
from statistics import median

HERE = Path(__file__).resolve().parent


def compare(arms, target):
    if len(arms) != 2:
        raise ValueError("expected two arms")
    for field in (
        "copilot_version",
        "lines_per_response",
        "provider_limits_env",
        "settle_s",
    ):
        if arms[0][field] != arms[1][field]:
            raise ValueError(f"unmatched {field}")
    rows = [
        [dict(zip(r["row_fields"], row, strict=True)) for row in r["rows"]]
        for r in arms
    ]
    n = min(map(len, rows))
    if not n:
        raise ValueError("no shared turns")
    for i, (a, b) in enumerate(zip(rows[0][:n], rows[1][:n], strict=True)):
        for row in (a, b):
            if (
                row["turn"] != i
                or not row["visible"]
                or not row["prompt_marker_in_request"]
                or row["new_requests"] != 1
                or row["request_total"] != i + 1
                or row["marker"] != f"ENDREPLY{i:04d}"
            ):
                raise ValueError(f"unverified turn {i}")
        if a["request_bytes"] != b["request_bytes"]:
            raise ValueError(f"unmatched request length at turn {i}")
    checkpoints = [{x["turns_completed"]: x for x in r["checkpoints"]} for r in arms]
    common = max(k for k in checkpoints[0].keys() & checkpoints[1].keys() if k <= n)
    out = []
    for run, data, times in zip(arms, rows, checkpoints, strict=True):
        window = data[max(0, n - 25) : n]
        out.append(
            {
                "arm": run["arm"],
                "completed_replies": run["turns_completed"],
                "requests": run["request_count_observed"],
                "clean_exit": run["close"]["clean"],
                "timed_out": run["timed_out"],
                "checkpoint_elapsed_s": times[common]["elapsed_s"],
                "last_window_median_mib": {
                    name: round(median(row[name + "_kib"] for row in window) / 1024, 2)
                    for name in ("pss", "rss", "pss_anon")
                },
            }
        )
    passed = n == target["turns_per_arm"] and all(
        run["completed"]
        and run["close"]["clean"]
        and not run["timed_out"]
        and not run["tool_grants"]
        and not run["unexpected_requests"]
        and run["turns_completed"] == run["turns_requested"] == len(run["rows"]) == n
        and run["lines_per_response"] == target["lines_per_turn"]
        and run["request_count_ok"]
        and run["observed_output_markers"]
        == target["required_visible_reply_markers_per_arm"]
        for run in arms
    )
    return {
        "sustained_gate_passed": passed,
        "common_replies": n,
        "timed_checkpoint_replies": common,
        "window_replies": len(window),
        "arms": out,
    }


if __name__ == "__main__":
    source = HERE.parent / "session/newer/results"
    reports = [
        json.loads((source / f"pty_{name}.json").read_text())
        for name in ("default", "optimize_for_size")
    ]
    spec = json.loads((HERE / "acceptance.json").read_text())
    print(json.dumps(compare(reports, spec["sustained"]), indent=2))
