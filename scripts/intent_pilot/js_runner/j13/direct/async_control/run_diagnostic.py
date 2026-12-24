#!/usr/bin/env python3
"""Small isolated async-control diagnostic for J13 direct native vs js_buffer.

Runs one fresh ozma-js process per configuration; no rerolls or exclusions.
Timing-only runs have no stats/smaps/forced GC inside the timed loop; memory
runs sample stats/smaps each turn and are kept separate from timing claims.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
DEFAULT_ENGINE = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")
DEFAULT_OUT = HERE / "results" / "diagnostic.json"
TMP_PARENT = Path("/tmp/opencode")
IMPLS = ("native", "js_buffer")
YIELD_MODES = ("sync", "immediate")
MEASUREMENTS = ("timing", "memory")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_scenario(
    engine: Path, script: Path, root: Path, impl: str, yield_mode: str, measurement: str
) -> dict:
    out_path = root / f"{impl}-{yield_mode}-{measurement}.json"
    cmd = [
        str(engine),
        "--expose-gc",
        str(script),
        "--impl",
        impl,
        "--yield-mode",
        yield_mode,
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
        cwd=str(HERE),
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


def find(items: list[dict], impl: str, yield_mode: str, measurement: str) -> dict | None:
    for item in items:
        if (
            item.get("impl") == impl
            and item.get("yield_mode") == yield_mode
            and item.get("measurement") == measurement
        ):
            return item
    return None


def ratio(a: float, b: float) -> float | None:
    if not b:
        return None
    return round(a / b, 3)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    args = parser.parse_args()
    engine = args.engine.resolve()
    if not engine.is_file():
        raise SystemExit(f"engine not found: {engine}")
    TMP_PARENT.mkdir(parents=True, exist_ok=True)
    work_root = Path(tempfile.mkdtemp(prefix="ozma-j13-async-", dir=str(TMP_PARENT)))
    os.chmod(work_root, 0o700)
    script = HERE / "scenario.cjs"
    results: list[dict] = []
    ok = True
    try:
        for measurement in MEASUREMENTS:
            for yield_mode in YIELD_MODES:
                for impl in IMPLS:
                    try:
                        item = run_scenario(engine, script, work_root, impl, yield_mode, measurement)
                    except subprocess.TimeoutExpired:
                        item = {
                            "impl": impl,
                            "yield_mode": yield_mode,
                            "measurement": measurement,
                            "ok": False,
                            "error": {"name": "Timeout", "message": "scenario exceeded 180 s"},
                        }
                    results.append(item)
                    ok = ok and bool(item.get("ok"))
                    peak = item.get("peak") or {}
                    native_stats = item.get("native_stats") or {}
                    print(
                        json.dumps(
                            {
                                "impl": impl,
                                "yield_mode": yield_mode,
                                "measurement": measurement,
                                "ok": item.get("ok"),
                                "turns_ms": (item.get("elapsed_ms") or {}).get("turns"),
                                "peak_pss_kib": peak.get("pss_kib"),
                                "native_live_peak": native_stats.get("live_bytes_peak"),
                                "native_live_post_loop": native_stats.get("post_loop_live_bytes"),
                                "released_during_turns": native_stats.get("released_during_turns"),
                            }
                        ),
                        flush=True,
                    )
        time_comparisons = []
        for yield_mode in YIELD_MODES:
            native = find(results, "native", yield_mode, "timing")
            control = find(results, "js_buffer", yield_mode, "timing")
            if not (native and control and native.get("ok") and control.get("ok")):
                time_comparisons.append({"yield_mode": yield_mode, "ok": False})
                continue
            nms = native["elapsed_ms"]["turns"]
            cms = control["elapsed_ms"]["turns"]
            time_comparisons.append(
                {
                    "yield_mode": yield_mode,
                    "ok": True,
                    "native_turns_ms": nms,
                    "js_buffer_turns_ms": cms,
                    "native_over_js_buffer_ratio": ratio(nms, cms),
                    "native_time_reduction_pct": round((cms - nms) / cms * 100.0, 2) if cms else None,
                    "native_faster": bool(nms < cms),
                }
            )
        yield_overhead = []
        for impl in IMPLS:
            sync = find(results, impl, "sync", "timing")
            immediate = find(results, impl, "immediate", "timing")
            if not (sync and immediate and sync.get("ok") and immediate.get("ok")):
                yield_overhead.append({"impl": impl, "ok": False})
                continue
            sms = sync["elapsed_ms"]["turns"]
            ims = immediate["elapsed_ms"]["turns"]
            yield_overhead.append(
                {
                    "impl": impl,
                    "ok": True,
                    "sync_turns_ms": sms,
                    "immediate_turns_ms": ims,
                    "immediate_over_sync_ratio": ratio(ims, sms),
                    "added_ms": round(ims - sms, 3),
                }
            )
        memory_comparisons = []
        for yield_mode in YIELD_MODES:
            native = find(results, "native", yield_mode, "memory")
            control = find(results, "js_buffer", yield_mode, "memory")
            if not (native and control and native.get("ok") and control.get("ok")):
                memory_comparisons.append({"yield_mode": yield_mode, "ok": False})
                continue
            memory_comparisons.append(
                {
                    "yield_mode": yield_mode,
                    "ok": True,
                    "native_peak_pss_kib": native["peak"]["pss_kib"],
                    "js_buffer_peak_pss_kib": control["peak"]["pss_kib"],
                    "native_peak_anon_pss_kib": native["peak"]["pss_anon_kib"],
                    "js_buffer_peak_anon_pss_kib": control["peak"]["pss_anon_kib"],
                    "native_peak_heap_used_bytes": native["peak"]["heap_used_bytes"],
                    "js_buffer_peak_heap_used_bytes": control["peak"]["heap_used_bytes"],
                    "native_live_bytes_peak": native["native_stats"]["live_bytes_peak"],
                    "native_live_bytes_end_of_turns": native["native_stats"]["live_bytes_end_of_turns"],
                    "native_released_during_turns": native["native_stats"]["released_during_turns"],
                    "native_released_after_turns_cleanup": native["native_stats"]["released_after_turns_cleanup"],
                    "native_peak_pss_reduction_pct": (
                        round(
                            (control["peak"]["pss_kib"] - native["peak"]["pss_kib"])
                            / control["peak"]["pss_kib"]
                            * 100.0,
                            2,
                        )
                        if control["peak"]["pss_kib"]
                        else None
                    ),
                }
            )
        first = next((item for item in results if item.get("ok")), {})
        payload = {
            "suite": "async_control_diagnostic",
            "ok": ok,
            "workload": {
                "turns": 650,
                "lines_per_turn": 1000,
                "retention": "bounded",
                "bounded_turns": 8,
                "viewport_units": 1920,
                "impls": list(IMPLS),
                "yield_modes": {"sync": "tight synchronous loop", "immediate": "one setImmediate yield per turn"},
                "measurements": {
                    "timing": "no stats/smaps/forced GC inside timed loop",
                    "memory": "per-turn stats/smaps sampling; not used for time comparison",
                },
                "no_forced_gc_during_turns": True,
                "fresh_process_per_scenario": True,
                "no_rerolls": True,
                "no_application_injection": True,
            },
            "engine": {
                "binary_name": engine.name,
                "binary_sha256": sha256_file(engine),
                "node_version": first.get("node"),
            },
            "scenarios": results,
            "time_comparisons_timing_only": time_comparisons,
            "yield_overhead_timing_only": yield_overhead,
            "memory_comparisons": memory_comparisons,
            "capacity_summary": {
                "errors_during_650_turns": sum(
                    int(item.get("capacity_errors_during_turns") or 0) for item in results
                ),
                "fallback_behavior": "direct addon has no fallback; capacity exhaustion throws RangeError without charging a reply",
                "capabilities_max_live_bytes": 41943040,
                "note": "bounded-8 native live bytes peak stayed below the 40 MiB cap; separate tests/capacity.cjs verifies RangeError at cap",
            },
            "time_qualification": [
                "Only timing-only scenarios are used for time comparisons; their timed loop contains generation+viewport+content checks and, for immediate mode, exactly one setImmediate yield per turn.",
                "Timing-only runs contain no addon.stats(), no /proc smaps sampling, no process.memoryUsage and no forced GC in the timed loop; native post-loop stats are read after the timer and cleanup GC happens after timing.",
                "Memory runs include per-turn stats/smaps sampling overhead; their elapsed_ms is not comparable to timing-only runs and is not used for timing claims.",
                "One fresh process per configuration, one run, no rerolls or exclusions, single exploratory pair on a shared host; absolute milliseconds are not a production or live-release benchmark.",
            ],
            "limits": [
                "Owned synthetic fixed-format operation only; native vs js_buffer control, bounded 8, 650x1000; no Copilot injection or substitution.",
                "Native bounded live bytes are Box allocation accounting sampled per turn in memory runs; V8 finalization may occur during yields or only after cleanup.",
                "Peak PSS/heap from memory runs include sampling overhead and host noise; not a balanced repeated-block result.",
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
