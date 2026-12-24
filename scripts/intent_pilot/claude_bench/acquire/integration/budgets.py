#!/usr/bin/env python3
"""Apply explicit memory budgets to the integrated long-session measurements."""

from __future__ import annotations

import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPORT = HERE / "report.json"
OUT = HERE / "budgets.json"
PER_SESSION_BUDGET_MIB = 192
GROUP_8_BUDGET_MIB = 1024


def kib_to_mib(value: int) -> float:
    return round(value / 1024, 3)


def main() -> None:
    report = json.loads(REPORT.read_text())
    checks: list[dict] = []
    arms: list[dict] = []

    def check(name: str, ok: bool, detail=None) -> None:
        checks.append({"name": name, "ok": bool(ok), "detail": detail})
        if not ok:
            raise AssertionError(f"{name}: {detail}")

    workload = report["workload"]
    check("workload_650x1000", workload["turns"] == 650 and workload["lines_per_turn"] == 1000)
    for runtime in ("node", "bun"):
        q = report["qualification"][runtime]
        check(f"{runtime}_full_sweep_parity",
              q["sweep"]["total_global_lines"] == 651598
              and q["sweep"]["viewport_count"] == 16290
              and q["sweep"]["mismatches"] == 0
              and q["sweep"]["all_digests_equal"] is True)

    for runtime in ("node", "bun"):
        for host in ("baseline", "optimized", "native"):
            for count in (1, 4, 8):
                batch = report["concurrency"][runtime][host][str(count)]
                status = batch["status"]
                if status == "skipped_resource_limit":
                    row = {"runtime": runtime, "host": host, "sessions": count,
                           "status": status, "fits_per_session": None,
                           "fits_group_8": False,
                           "reason": batch.get("memory_gate", {}).get("reason", "resource limit")}
                    arms.append(row)
                    continue
                agg = batch["aggregate"]
                pss = agg["final_pss_kib_sum"]
                per_session_kib = pss / count
                fits_session = per_session_kib <= PER_SESSION_BUDGET_MIB * 1024
                fits_group = count < 8 or pss <= GROUP_8_BUDGET_MIB * 1024
                check(f"{runtime}_{host}_{count}_isolation",
                      batch["status"] == "ok" and batch["lingering_pids"] == []
                      and agg["isolation"]["unique_sessions"] is True
                      and agg["isolation"]["distinct_final_response_sha256"] is True
                      and agg["isolation"]["own_marker_only"] is True)
                arms.append({
                    "runtime": runtime, "host": host, "sessions": count, "status": status,
                    "final_pss_kib": pss, "final_pss_mib": kib_to_mib(pss),
                    "per_session_pss_mib": kib_to_mib(per_session_kib),
                    "fits_per_session": fits_session,
                    "fits_group_8": fits_group,
                    "wall_ms": agg["wall_ms"],
                })

    # Budget assertions. The low-memory hosts should pass; eager baselines should not.
    for runtime in ("node", "bun"):
        for host in ("optimized", "native"):
            for count in (1, 4, 8):
                row = next(a for a in arms if a["runtime"] == runtime and a["host"] == host and a["sessions"] == count)
                check(f"{runtime}_{host}_{count}_passes_budget",
                      row["status"] == "ok" and row["fits_per_session"] and row["fits_group_8"], row)
        base1 = next(a for a in arms if a["runtime"] == runtime and a["host"] == "baseline" and a["sessions"] == 1)
        check(f"{runtime}_baseline_1_exceeds_per_session_budget", base1["fits_per_session"] is False, base1)
    node_base8 = next(a for a in arms if a["runtime"] == "node" and a["host"] == "baseline" and a["sessions"] == 8)
    check("node_baseline_8_exceeds_group_budget", node_base8["fits_group_8"] is False, node_base8)
    bun_base8 = next(a for a in arms if a["runtime"] == "bun" and a["host"] == "baseline" and a["sessions"] == 8)
    check("bun_baseline_8_not_run_under_resource_gate", bun_base8["status"] == "skipped_resource_limit")

    # Admissible selection at 8 sessions under the group budget.
    selections = {}
    for runtime in ("node", "bun"):
        feasible = [a for a in arms if a["runtime"] == runtime and a["sessions"] == 8
                    and a["status"] == "ok" and a["fits_group_8"] and a["host"] != "baseline"]
        if not feasible:
            check(f"{runtime}_has_feasible_8_session_arm", False)
        chosen = min(feasible, key=lambda a: (a["final_pss_kib"], a["wall_ms"])) if feasible else None
        selections[runtime] = {"selected": chosen["host"], "final_pss_mib": chosen["final_pss_mib"],
                               "wall_ms": chosen["wall_ms"]} if chosen else None
    for runtime in ("node", "bun"):
        check(f"{runtime}_selection_is_optimized", selections[runtime]["selected"] == "optimized", selections[runtime])

    create = report["resume"]["create"]
    for runtime in ("node", "bun"):
        row = report["resume"]["verify"][runtime]
        check(f"resume_{runtime}_lazy_and_parity",
              row["lazy_reopen"]["initial_turn_reads"] == 0
              and row["sweep"]["digest"] == create["sweep"]["digest"]
              and row["sweep"]["matches_expected"] is True
              and row["marker_audit"]["recent_markers_retained"] is True
              and row["marker_audit"]["recent_count"] == 50
              and row["marker_audit"]["records_verified"] == 650
              and row["corruption"]["all_rejected"] is True)
    check("integration_assertions_ok", all(a["ok"] for a in report["assertions"]))
    result = {
        "schema": "ozma.claude_bench.acquire.integration.budgets/1",
        "budgets": {"per_session_pss_mib": PER_SESSION_BUDGET_MIB,
                    "group_8_pss_mib": GROUP_8_BUDGET_MIB},
        "arms": arms,
        "selections": selections,
        "checks": checks,
        "all_passed": all(c["ok"] for c in checks),
    }
    OUT.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({"all_passed": result["all_passed"], "checks": len(checks),
                      "selections": selections}, indent=2))


if __name__ == "__main__":
    main()
