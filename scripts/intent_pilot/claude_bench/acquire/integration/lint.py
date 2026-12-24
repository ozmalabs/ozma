#!/usr/bin/env python3
"""Syntax/source/report invariant lint for F11/F12 integration."""

from __future__ import annotations

import argparse
import ast
import hashlib
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCE_FILES = [
    "workload_ext.mjs",
    "endpoint.mjs",
    "reference_ext.mjs",
    "native_host.mjs",
    "sweep.mjs",
    "worker.mjs",
    "qualify.mjs",
    "resume.mjs",
    "run_suite.mjs",
    "lint.py",
]


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def add(checks: list[dict], name: str, condition: bool, detail=None) -> None:
    checks.append({"name": name, "ok": bool(condition), "detail": detail})


def validate_report(report_path: Path) -> list[dict]:
    checks: list[dict] = []
    if not report_path.is_file():
        add(checks, "report_exists", False, str(report_path))
        return checks
    try:
        report = json.loads(report_path.read_text())
    except Exception as exc:  # noqa: BLE001
        add(checks, "report_json_valid", False, str(exc))
        return checks
    add(checks, "report_schema",
        report.get("schema") == "ozma.claude_bench.acquire.integration.report/1",
        report.get("schema"))
    workload = report.get("workload", {})
    add(checks, "workload_650x1000_120x40",
        workload.get("turns") == 650
        and workload.get("lines_per_turn") == 1000
        and workload.get("rows") == 40
        and workload.get("cols") == 120,
        {k: workload.get(k) for k in ("turns", "lines_per_turn", "rows", "cols")})
    expected_lines = 2 + (650 - 1) * (1000 + 4)
    expected_viewports = (expected_lines + 40 - 1) // 40
    add(checks, "workload_line_viewport_counts",
        workload.get("total_global_lines_expected") == expected_lines
        and workload.get("viewport_count_expected") == expected_viewports,
        {"lines": expected_lines, "viewports": expected_viewports})

    assertions = report.get("assertions", [])
    add(checks, "assertions_nonempty", len(assertions) >= 40, len(assertions))
    failed = [item.get("name") for item in assertions if not item.get("ok")]
    add(checks, "assertions_all_ok", not failed, failed)

    recorded_sources = report.get("environment", {}).get("source_files", {})
    source_ok = True
    for name in SOURCE_FILES:
        path = HERE / name
        if not path.is_file() or recorded_sources.get(name) != sha256_file(path):
            source_ok = False
    add(checks, "report_source_digests_match", source_ok,
        [name for name in SOURCE_FILES if recorded_sources.get(name) != sha256_file(HERE / name)])

    qualification = report.get("qualification", {})
    for runtime in ("node", "bun"):
        q = qualification.get(runtime, {})
        steps = q.get("per_append_steps", {})
        add(checks, f"{runtime}_qual_steps",
            steps.get("steps_checked") == 650
            and steps.get("last_global_line_mismatches") == 0,
            steps)
        sweep = q.get("sweep", {})
        add(checks, f"{runtime}_qual_sweep_counts",
            sweep.get("total_global_lines") == expected_lines
            and sweep.get("rendered_rows_covered") == expected_lines
            and sweep.get("viewport_count") == expected_viewports
            and sweep.get("all_global_lines_covered") is True
            and sweep.get("mismatches") == 0,
            {"lines": sweep.get("total_global_lines"), "viewports": sweep.get("viewport_count")})
        digests = sweep.get("digests", {})
        add(checks, f"{runtime}_qual_digests",
            sweep.get("all_digests_equal") is True
            and len(digests) == 4
            and len(set(digests.values())) == 1
            and sweep.get("reference_digest") == digests.get("baseline"),
            digests)
        add(checks, f"{runtime}_qual_line_counts",
            sweep.get("line_counts", {}).get("baseline") == expected_lines
            and sweep.get("line_counts", {}).get("optimized") == expected_lines
            and sweep.get("line_counts", {}).get("native") == expected_lines
            and sweep.get("reference_line_count") == expected_lines,
            sweep.get("line_counts"))
        final = q.get("final_response", {})
        add(checks, f"{runtime}_qual_final_bytes",
            final.get("all_hosts_exact_bytes_match") is True
            and final.get("same_digest") is True
            and final.get("code_lines") == 1000
            and final.get("assistant_lines") == 1003,
            {"sha": final.get("expected_sha256"), "bytes": final.get("assistant_bytes")})
    qn = qualification.get("node", {})
    qb = qualification.get("bun", {})
    add(checks, "qual_cross_runtime_digest",
        qn.get("sweep", {}).get("reference_digest")
        == qb.get("sweep", {}).get("reference_digest"),
        {"node": qn.get("sweep", {}).get("reference_digest"),
         "bun": qb.get("sweep", {}).get("reference_digest")})

    concurrency = report.get("concurrency", {})
    for runtime in ("node", "bun"):
        for host in ("optimized", "native"):
            for count in (1, 4, 8):
                batch = concurrency.get(runtime, {}).get(host, {}).get(str(count), {})
                workers = batch.get("workers", [])
                agg = batch.get("aggregate") or {}
                ok = (
                    batch.get("status") == "ok"
                    and len(workers) == count
                    and batch.get("failures") == []
                    and batch.get("lingering_pids") == []
                    and agg.get("per_worker_checks_ok") is True
                    and agg.get("no_lingering_children") is True
                    and agg.get("isolation", {}).get("unique_sessions") is True
                    and agg.get("isolation", {}).get("distinct_final_response_sha256") is True
                    and agg.get("isolation", {}).get("own_marker_only") is True
                )
                if workers:
                    sum_pss = sum(w["external_final_proc_sample"]["pss_kib"] for w in workers)
                    sum_rss = sum(w["external_final_proc_sample"]["rss_kib"] for w in workers)
                    ok = ok and agg.get("final_pss_kib_sum") == sum_pss
                    ok = ok and agg.get("final_rss_kib_sum") == sum_rss
                    ok = ok and agg.get("final_heap_used_bytes_sum") == sum(
                        w["internal_memory"]["heap_used_bytes"] for w in workers)
                    ok = ok and all(
                        w["final_response_exact_bytes_match"] is True
                        and w["sweep_digest"] == w["reference_digest"]
                        and w["total_global_lines"] == expected_lines
                        and w["all_global_lines_covered"] is True
                        for w in workers
                    )
                    ok = ok and len({w["session"] for w in workers}) == count
                    ok = ok and len({w["final_response_sha256"] for w in workers}) == count
                add(checks, f"concurrency_{runtime}_{host}_n{count}", ok,
                    {"status": batch.get("status"), "workers": len(workers),
                     "pss_sum": agg.get("final_pss_kib_sum")})
        for count in (1, 4):
            batch = concurrency.get(runtime, {}).get("baseline", {}).get(str(count), {})
            agg = batch.get("aggregate") or {}
            workers = batch.get("workers", [])
            add(checks, f"concurrency_{runtime}_baseline_n{count}",
                batch.get("status") == "ok" and len(workers) == count
                and batch.get("lingering_pids") == []
                and agg.get("per_worker_checks_ok") is True
                and agg.get("isolation", {}).get("unique_sessions") is True
                and agg.get("isolation", {}).get("own_marker_only") is True
                and agg.get("final_pss_kib_sum") == sum(
                    w["external_final_proc_sample"]["pss_kib"] for w in workers),
                {"status": batch.get("status"), "pss_sum": agg.get("final_pss_kib_sum")})
        base8 = concurrency.get(runtime, {}).get("baseline", {}).get("8", {})
        add(checks, f"concurrency_{runtime}_baseline_n8_accounted",
            base8.get("status") == "ok"
            or (base8.get("status") == "skipped_resource_limit"
                and isinstance(base8.get("reason"), str)
                and len(base8.get("reason", "")) > 0),
            {"status": base8.get("status"), "reason": base8.get("reason")})

    table = report.get("summary", {}).get("single_process_table", [])
    add(checks, "single_table_rows", len(table) == 6,
        [(row.get("runtime"), row.get("host")) for row in table])
    by_key = {(row["runtime"], row["host"]): row for row in table}
    for runtime in ("node", "bun"):
        if not all((runtime, host) in by_key for host in ("baseline", "optimized", "native")):
            add(checks, f"{runtime}_single_rows_present", False)
            continue
        base = by_key[(runtime, "baseline")]
        opt = by_key[(runtime, "optimized")]
        nat = by_key[(runtime, "native")]
        add(checks, f"{runtime}_single_optimized_lower",
            opt["final_pss_kib"] < base["final_pss_kib"]
            and opt["final_heap_used_bytes"] * 2 < base["final_heap_used_bytes"],
            {"baseline_pss": base["final_pss_kib"], "optimized_pss": opt["final_pss_kib"]})
        add(checks, f"{runtime}_single_native_lower",
            nat["final_pss_kib"] < base["final_pss_kib"]
            and nat["final_heap_used_bytes"] * 2 < base["final_heap_used_bytes"],
            {"baseline_pss": base["final_pss_kib"], "native_pss": nat["final_pss_kib"]})
        add(checks, f"{runtime}_single_cache_caps",
            opt["cache_peak_bytes"] <= opt["cache_max_bytes"]
            and nat["cache_peak_bytes"] <= nat["cache_max_bytes"]
            and opt["cache_totals"]["evictions"] > 0
            and nat["cache_totals"]["evictions"] > 0,
            {"opt_peak": opt["cache_peak_bytes"], "nat_peak": nat["cache_peak_bytes"]})
        add(checks, f"{runtime}_single_native_store",
            nat["native_records"] == 650
            and nat["native_transcript_bytes"] > 32 * 1024 * 1024,
            {"records": nat["native_records"], "bytes": nat["native_transcript_bytes"]})
        add(checks, f"{runtime}_single_sweep_counts",
            all(row["viewport_count"] == expected_viewports
                and row["total_global_lines"] == expected_lines
                for row in (base, opt, nat)))
        add(checks, f"{runtime}_single_metrics_finite",
            all(row["final_pss_kib"] > 0 and row["final_rss_kib"] > 0
                and row["final_heap_used_bytes"] > 0
                and row["process_wall_ms"] > 0 and row["sweep_total_ms"] > 0
                for row in (base, opt, nat)))

    resume = report.get("resume", {})
    create = resume.get("create", {})
    create_digest = create.get("sweep", {}).get("digest")
    add(checks, "resume_create_counts",
        create.get("sweep", {}).get("total_global_lines") == expected_lines
        and create.get("sweep", {}).get("viewport_count") == expected_viewports
        and create.get("disk", {}).get("recordCount") == 650,
        {"digest": create_digest})
    for runtime in ("node", "bun"):
        verify = resume.get("verify", {}).get(runtime, {})
        lazy = verify.get("lazy_reopen", {})
        add(checks, f"resume_{runtime}_lazy_reopen",
            lazy.get("lazy") is True
            and lazy.get("initial_turn_reads") == 0
            and lazy.get("initial_parsed_lines") == 0
            and lazy.get("initial_turn_cache_entries") == 0
            and lazy.get("initial_records") == 650,
            lazy)
        add(checks, f"resume_{runtime}_sweep_digest",
            verify.get("sweep", {}).get("matches_expected") is True
            and verify.get("sweep", {}).get("digest") == create_digest
            and verify.get("sweep", {}).get("total_global_lines") == expected_lines
            and verify.get("sweep", {}).get("viewport_count") == expected_viewports
            and verify.get("sweep", {}).get("all_global_lines_covered") is True,
            {"digest": verify.get("sweep", {}).get("digest"), "expected": create_digest})
        audit = verify.get("marker_audit", {})
        add(checks, f"resume_{runtime}_markers",
            audit.get("records_verified") == 650
            and audit.get("all_record_bytes_match") is True
            and audit.get("ctmark_count") == 650
            and audit.get("ctmark_set_ok") is True
            and audit.get("endreply_count") == 650
            and audit.get("endreply_set_ok") is True
            and audit.get("recent_count") == 50
            and audit.get("recent_markers_retained") is True
            and audit.get("session_marker_set_ok") is True,
            {"records": audit.get("records_verified"), "recent": audit.get("recent_count")})
        corruption = verify.get("corruption", {})
        add(checks, f"resume_{runtime}_corruption_rejected",
            corruption.get("all_rejected") is True
            and len(corruption.get("checks", [])) >= 6
            and all(item.get("rejected") is True and item.get("opened") is False
                    for item in corruption.get("checks", [])),
            [item.get("name") for item in corruption.get("checks", [])])
        final = verify.get("final_response", {})
        add(checks, f"resume_{runtime}_final_bytes",
            final.get("matches_expected") is True
            and final.get("exact_bytes_match") is True
            and final.get("assistant_sha256") == create.get("final_response", {}).get("assistant_sha256"),
            final.get("assistant_sha256"))
    return checks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    checks: list[dict] = []
    for name in SOURCE_FILES:
        path = HERE / name
        if not path.is_file():
            add(checks, f"exists:{name}", False, str(path))
            continue
        add(checks, f"exists:{name}", True)
        text = path.read_text()
        if name.endswith(".py"):
            try:
                ast.parse(text)
                add(checks, f"python_parse:{name}", True)
            except SyntaxError as exc:
                add(checks, f"python_parse:{name}", False, str(exc))
        else:
            proc = subprocess.run(
                ["node", "--check", str(path)],
                cwd=HERE,
                capture_output=True,
                text=True,
                check=False,
                timeout=60,
            )
            add(checks, f"node_syntax:{name}", proc.returncode == 0,
                (proc.stderr or proc.stdout).strip()[:1000])
        add(checks, f"no_tabs:{name}", "\t" not in text)
        add(checks, f"no_trailing_whitespace:{name}",
            all(line == line.rstrip() for line in text.splitlines()))
        add(checks, f"newline_at_eof:{name}", text.endswith("\n"))
    if args.report is not None:
        checks.extend(validate_report(args.report))
    else:
        default_report = HERE / "report.json"
        if default_report.is_file():
            checks.extend(validate_report(default_report))
    failed = [item["name"] for item in checks if not item["ok"]]
    result = {
        "schema": "ozma.claude_bench.acquire.integration.lint/1",
        "ok": len(failed) == 0,
        "total": len(checks),
        "passed": len(checks) - len(failed),
        "failed": failed,
        "checks": checks,
    }
    if args.output is not None:
        args.output.write_text(json.dumps(result, indent=2) + "\n")
    print(f"lint: {result['passed']}/{result['total']} checks passed; ok={result['ok']}")
    if failed:
        print("failed: " + ", ".join(failed), file=sys.stderr)
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
