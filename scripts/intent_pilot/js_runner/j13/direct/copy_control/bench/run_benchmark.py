#!/usr/bin/env python3
"""Run copy-control diagnostic: copy vs external vs stock, bounded/retained."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_ENGINE = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")
DEFAULT_OUT = ROOT / "results" / "benchmark.json"
TMP_PARENT = Path("/tmp/opencode")
IMPLS = ("copy", "external", "stock")
RETENTIONS = ("bounded", "retained")
MEASUREMENTS = ("timing", "memory")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_scenario(engine: Path, script: Path, root: Path, impl: str, retention: str, measurement: str) -> dict:
    out_path = root / f"{impl}-{retention}-{measurement}.json"
    cmd = [
        str(engine),
        "--expose-gc",
        str(script),
        "--impl",
        impl,
        "--retention",
        retention,
        "--measurement",
        measurement,
        "--turns",
        "650",
        "--lines",
        "1000",
        "--viewport-units",
        "1920",
        "--bounded-turns",
        "8",
        "--out",
        str(out_path),
    ]
    env = os.environ.copy()
    env["TMPDIR"] = str(root)
    env["HOME"] = str(root)
    env["NO_COLOR"] = "1"
    completed = subprocess.run(
        cmd,
        cwd=str(ROOT),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=180,
        check=False,
    )
    if out_path.is_file():
        try:
            data = json.loads(out_path.read_text())
        except Exception as error:  # noqa: BLE001
            data = {"ok": False, "error": {"name": type(error).__name__, "message": str(error)}}
        out_path.unlink()
    else:
        data = {
            "ok": False,
            "error": {"name": "MissingScenarioResult", "message": f"child exit {completed.returncode}"},
        }
    if completed.returncode != 0 and data.get("ok"):
        data["ok"] = False
        data["error"] = {"name": "ChildExit", "message": f"child exit {completed.returncode}"}
    data["child_exit_code"] = completed.returncode
    data["stdout"] = completed.stdout.replace(str(root), "<private-tmp>").strip()
    data["stderr"] = completed.stderr.replace(str(root), "<private-tmp>").strip()
    return data


def find(items: list[dict], impl: str, retention: str, measurement: str) -> dict | None:
    for item in items:
        if (
            item.get("impl") == impl
            and item.get("retention") == retention
            and item.get("measurement") == measurement
        ):
            return item
    return None


def ratio(a: float, b: float) -> float | None:
    if not b:
        return None
    return round(a / b, 3)


def pct_reduction(before: float, after: float) -> float | None:
    if not before:
        return None
    return round((before - after) / before * 100.0, 2)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    args = parser.parse_args()
    engine = args.engine.resolve()
    if not engine.is_file():
        raise SystemExit(f"engine not found: {engine}")
    TMP_PARENT.mkdir(parents=True, exist_ok=True)
    work_root = Path(tempfile.mkdtemp(prefix="ozma-j13-copy-", dir=str(TMP_PARENT)))
    os.chmod(work_root, 0o700)
    script = ROOT / "bench" / "scenario.cjs"
    results: list[dict] = []
    ok = True
    try:
        for retention in RETENTIONS:
            for measurement in MEASUREMENTS:
                for impl in IMPLS:
                    try:
                        item = run_scenario(engine, script, work_root, impl, retention, measurement)
                    except subprocess.TimeoutExpired:
                        item = {
                            "impl": impl,
                            "retention": retention,
                            "measurement": measurement,
                            "ok": False,
                            "error": {"name": "Timeout", "message": "scenario exceeded 180 s"},
                        }
                    results.append(item)
                    ok = ok and bool(item.get("ok"))
                    peak = item.get("peak") or {}
                    copy_acct = item.get("copy_accounting") or {}
                    print(
                        json.dumps(
                            {
                                "impl": impl,
                                "retention": retention,
                                "measurement": measurement,
                                "ok": item.get("ok"),
                                "turns_ms": (item.get("elapsed_ms") or {}).get("turns"),
                                "peak_pss_kib": peak.get("pss_kib"),
                                "peak_temp_box_bytes": copy_acct.get("peak_temp_box_bytes"),
                                "live_box_final": copy_acct.get("live_box_bytes_final"),
                            }
                        ),
                        flush=True,
                    )
        timing_comparisons = []
        for retention in RETENTIONS:
            copy = find(results, "copy", retention, "timing")
            external = find(results, "external", retention, "timing")
            stock = find(results, "stock", retention, "timing")
            if not all(x and x.get("ok") for x in (copy, external, stock)):
                timing_comparisons.append({"retention": retention, "ok": False})
                continue
            cms = copy["elapsed_ms"]["turns"]
            ems = external["elapsed_ms"]["turns"]
            sms = stock["elapsed_ms"]["turns"]
            timing_comparisons.append(
                {
                    "retention": retention,
                    "ok": True,
                    "copy_turns_ms": cms,
                    "external_turns_ms": ems,
                    "stock_turns_ms": sms,
                    "copy_over_external_ratio": ratio(cms, ems),
                    "copy_vs_external_time_reduction_pct": pct_reduction(ems, cms),
                    "copy_over_stock_ratio": ratio(cms, sms),
                    "copy_vs_stock_time_reduction_pct": pct_reduction(sms, cms),
                    "external_over_stock_ratio": ratio(ems, sms),
                    "copy_faster_than_external": bool(cms < ems),
                    "copy_faster_than_stock": bool(cms < sms),
                }
            )
        memory_comparisons = []
        for retention in RETENTIONS:
            copy = find(results, "copy", retention, "memory")
            external = find(results, "external", retention, "memory")
            stock = find(results, "stock", retention, "memory")
            if not all(x and x.get("ok") for x in (copy, external, stock)):
                memory_comparisons.append({"retention": retention, "ok": False})
                continue
            cp = copy["peak"]
            ep = external["peak"]
            sp = stock["peak"]
            memory_comparisons.append(
                {
                    "retention": retention,
                    "ok": True,
                    "copy_peak_pss_kib": cp["pss_kib"],
                    "external_peak_pss_kib": ep["pss_kib"],
                    "stock_peak_pss_kib": sp["pss_kib"],
                    "copy_vs_external_peak_pss_reduction_pct": pct_reduction(ep["pss_kib"], cp["pss_kib"]),
                    "copy_vs_stock_peak_pss_reduction_pct": pct_reduction(sp["pss_kib"], cp["pss_kib"]),
                    "copy_peak_anon_pss_kib": cp["pss_anon_kib"],
                    "external_peak_anon_pss_kib": ep["pss_anon_kib"],
                    "stock_peak_anon_pss_kib": sp["pss_anon_kib"],
                    "copy_peak_heap_used_bytes": cp["heap_used_bytes"],
                    "external_peak_heap_used_bytes": ep["heap_used_bytes"],
                    "stock_peak_heap_used_bytes": sp["heap_used_bytes"],
                    "copy_end_after_gc_pss_kib": copy["end_after_gc"]["pss_kib"],
                    "external_end_after_gc_pss_kib": external["end_after_gc"]["pss_kib"],
                    "stock_end_after_gc_pss_kib": stock["end_after_gc"]["pss_kib"],
                    "copy_accounting": copy.get("copy_accounting"),
                    "external_accounting": external.get("external_accounting"),
                    "external_finalization": external.get("finalization"),
                }
            )
        copy_runs = [item for item in results if item.get("impl") == "copy" and item.get("ok")]
        external_runs = [item for item in results if item.get("impl") == "external" and item.get("ok")]
        first = next((item for item in results if item.get("ok")), {})
        payload = {
            "suite": "copy_control_benchmark",
            "ok": ok,
            "workload": {
                "turns": 650,
                "lines_per_turn": 1000,
                "retentions": list(RETENTIONS),
                "bounded_turns": 8,
                "viewport_units": 1920,
                "yield_mode": "immediate (one setImmediate per turn)",
                "no_forced_gc_during_turns": True,
                "impls": list(IMPLS),
                "measurements": {
                    "timing": "clean timing-only: no stats/smaps/forced GC in timed loop",
                    "memory": "per-turn stats/smaps sampling; not used for timing comparison",
                },
                "fresh_process_per_scenario": True,
                "no_rerolls": True,
                "no_application_injection": True,
            },
            "controls": {
                "copy": "sibling j13_direct formatter -> final Box -> stable napi_create_string_latin1 immediate V8 copy -> Box dropped on return",
                "external": "existing external native addon (../direct.node): same sibling formatter -> Box retained behind external string finalizer",
                "stock": "efficient stock JS reusable Buffer write + Buffer.toString('latin1')",
            },
            "engine": {
                "binary_name": engine.name,
                "binary_sha256": sha256_file(engine),
                "node_version": first.get("node"),
            },
            "scenarios": results,
            "timing_only_comparisons": timing_comparisons,
            "memory_comparisons": memory_comparisons,
            "copy_accounting_summary": {
                "runs": len(copy_runs),
                "peak_temp_box_bytes_max": max(
                    ((item.get("copy_accounting") or {}).get("peak_temp_box_bytes") or 0) for item in copy_runs
                ),
                "live_box_bytes_after_call_max_observed_memory": max(
                    (
                        ((item.get("copy_accounting") or {}).get("live_box_bytes_after_call_max") or 0)
                        for item in copy_runs
                        if item.get("measurement") == "memory"
                    ),
                    default=0,
                ),
                "live_box_nonzero_samples_total": sum(
                    ((item.get("copy_accounting") or {}).get("live_box_bytes_after_call_nonzero_samples") or 0)
                    for item in copy_runs
                ),
                "box_released_before_return_all": all(
                    bool((item.get("copy_accounting") or {}).get("box_released_before_return")) for item in copy_runs
                ),
                "live_box_bytes_final_all_zero": all(
                    ((item.get("copy_accounting") or {}).get("live_box_bytes_final") == 0) for item in copy_runs
                ),
                "copied_bytes_into_v8_per_run": sorted(
                    {((item.get("copy_accounting") or {}).get("copied_bytes_into_v8_during_turns") or 0) for item in copy_runs}
                ),
                "copy_calls_per_run": sorted(
                    {((item.get("copy_accounting") or {}).get("copy_calls_during_turns") or 0) for item in copy_runs}
                ),
                "capacity_errors_during_turns": sum(
                    int(item.get("capacity_errors_during_turns") or 0) for item in results
                ),
            },
            "external_finalization_summary": {
                "runs": len(external_runs),
                "memory_live_peak": [
                    ((item.get("external_accounting") or {}).get("live_bytes_peak"))
                    for item in external_runs
                    if item.get("measurement") == "memory"
                ],
                "memory_live_end_of_turns": [
                    ((item.get("external_accounting") or {}).get("live_bytes_end_of_turns"))
                    for item in external_runs
                    if item.get("measurement") == "memory"
                ],
                "released_during_turns": [
                    ((item.get("external_accounting") or {}).get("released_during_turns"))
                    for item in external_runs
                ],
                "final_live_all_zero": all(
                    ((item.get("external_accounting") or {}).get("live_bytes_final") == 0) for item in external_runs
                ),
            },
            "time_qualification": [
                "Only timing-only scenarios are used for timing comparisons; no addon stats, /proc smaps, memory sampling, or forced GC occurs inside the timed loop.",
                "All scenarios include exactly one setImmediate yield per turn and bounded/retained generation+viewport/content checks; timing runs read addon stats only after the timer and run cleanup GC outside timing.",
                "Memory-sample runs include per-turn stats/smaps sampling overhead and are not used for timing claims.",
                "One fresh process per configuration, one run, no rerolls or exclusions, immediate yield fixed, no tuning; shared host single exploratory pairs, not a production or live-release benchmark.",
            ],
            "limits": [
                "Owned synthetic fixed-format fixture only; no Copilot injection or substitution; no file backing; no tuning.",
                "Copy uses stable napi_create_string_latin1 and releases the Box before returning; external owns the Box until V8 finalization; stock Buffer copies final string into V8.",
                "Copy accounting peak_temp_box_bytes is the max live Box bytes observed during generation/copy; memory runs sample live Box bytes each turn to verify release before return.",
                "PSS/heap from memory runs include sampling overhead and host noise; no balanced multi-block claim.",
            ],
        }
        args.out.parent.mkdir(parents=True, exist_ok=True)
        temporary = args.out.with_name(f"{args.out.name}.tmp-{os.getpid()}")
        temporary.write_text(json.dumps(payload, indent=2) + "\n")
        os.chmod(temporary, 0o600)
        temporary.replace(args.out)
    finally:
        shutil.rmtree(work_root, ignore_errors=True)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
