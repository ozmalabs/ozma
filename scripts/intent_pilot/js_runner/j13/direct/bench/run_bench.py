#!/usr/bin/env python3
"""Run direct synthetic-reply scenarios in fresh ozma-js processes."""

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
IMPLS = ("native", "js_join", "js_flat", "js_buffer")
RETENTIONS = ("retained", "bounded")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_scenario(engine: Path, script: Path, root: Path, impl: str, retention: str) -> dict:
    out_path = root / f"{impl}-{retention}.json"
    cmd = [
        str(engine),
        "--expose-gc",
        str(script),
        "--impl",
        impl,
        "--retention",
        retention,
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
    work_root = Path(tempfile.mkdtemp(prefix="ozma-j13-direct-bench-", dir=str(TMP_PARENT)))
    os.chmod(work_root, 0o700)
    script = ROOT / "bench" / "scenario.cjs"
    results: list[dict] = []
    ok = True
    try:
        for retention in RETENTIONS:
            for impl in IMPLS:
                try:
                    item = run_scenario(engine, script, work_root, impl, retention)
                except subprocess.TimeoutExpired:
                    item = {
                        "impl": impl,
                        "retention": retention,
                        "ok": False,
                        "error": {"name": "Timeout", "message": "scenario exceeded 180 s"},
                    }
                results.append(item)
                ok = ok and bool(item.get("ok"))
                print(
                    json.dumps(
                        {
                            "impl": impl,
                            "retention": retention,
                            "ok": item.get("ok"),
                            "peak_pss_kib": (item.get("peak") or {}).get("pss_kib"),
                            "peak_anon_kib": (item.get("peak") or {}).get("pss_anon_kib"),
                            "peak_heap_used_bytes": (item.get("peak") or {}).get("heap_used_bytes"),
                            "native_live_bytes_peak": item.get("native_live_bytes_peak"),
                            "turns_ms": (item.get("elapsed_ms") or {}).get("turns"),
                        }
                    ),
                    flush=True,
                )
        comparisons = []
        for retention in RETENTIONS:
            by_impl = {
                item["impl"]: item
                for item in results
                if item.get("retention") == retention and item.get("ok")
            }
            native = by_impl.get("native")
            for control in ("js_join", "js_flat", "js_buffer"):
                other = by_impl.get(control)
                if not (native and other):
                    comparisons.append({"retention": retention, "control": control, "ok": False})
                    continue
                npss = native["peak"]["pss_kib"]
                opss = other["peak"]["pss_kib"]
                nheap = native["peak"]["heap_used_bytes"]
                oheap = other["peak"]["heap_used_bytes"]
                ntime = native["elapsed_ms"]["turns"]
                otime = other["elapsed_ms"]["turns"]
                comparisons.append(
                    {
                        "retention": retention,
                        "control": control,
                        "ok": True,
                        "native_peak_pss_kib": npss,
                        "control_peak_pss_kib": opss,
                        "native_peak_pss_reduction_pct": pct_reduction(opss, npss),
                        "native_peak_anon_pss_kib": native["peak"]["pss_anon_kib"],
                        "control_peak_anon_pss_kib": other["peak"]["pss_anon_kib"],
                        "native_peak_anon_reduction_pct": pct_reduction(
                            other["peak"]["pss_anon_kib"], native["peak"]["pss_anon_kib"]
                        ),
                        "native_peak_heap_used_bytes": nheap,
                        "control_peak_heap_used_bytes": oheap,
                        "native_peak_heap_reduction_pct": pct_reduction(oheap, nheap),
                        "native_end_after_gc_pss_kib": native["end_after_gc"]["pss_kib"],
                        "control_end_after_gc_pss_kib": other["end_after_gc"]["pss_kib"],
                        "native_turns_ms": ntime,
                        "control_turns_ms": otime,
                        "turns_time_ratio": round(ntime / otime, 3),
                        "native_native_live_bytes_peak": native.get("native_live_bytes_peak"),
                        "native_native_live_cap_bytes": native.get("native_live_cap_bytes"),
                        "native_total_charged_bytes": native["copies"]["total_charged_bytes"],
                        "control_total_charged_bytes": other["copies"]["total_charged_bytes"],
                        "copy_charge_ratio": round(
                            native["copies"]["total_charged_bytes"]
                            / other["copies"]["total_charged_bytes"],
                            3,
                        ),
                        "native_memory_advantage": bool(npss < opss),
                        "native_time_advantage": bool(ntime < otime),
                    }
                )
        advantages_pss = [c for c in comparisons if c.get("ok") and c.get("native_memory_advantage")]
        advantages_time = [c for c in comparisons if c.get("ok") and c.get("native_time_advantage")]
        first = next((item for item in results if item.get("ok")), {})
        payload = {
            "suite": "benchmark",
            "ok": ok,
            "workload": {
                "turns": 650,
                "lines_per_turn": 1000,
                "unique_turns": True,
                "unique_turn_markers_verified": all(
                    item.get("unique_turn_markers_verified") for item in results if item.get("ok")
                ),
                "retentions": list(RETENTIONS),
                "bounded_turns": 8,
                "viewport_units": 1920,
                "semantics": "exact pty_engine24.synthetic_reply; ASCII/Latin1",
                "fresh_process_per_scenario": True,
                "no_forced_gc_in_turn_loop": True,
                "measurement": "/proc/self/smaps_rollup + process.memoryUsage + V8 heap stats sampled each turn; one cleanup GC after turns",
            },
            "controls": {
                "native": "Rust direct generation into final owned Box<[u8]>; node_api_create_external_string_latin1",
                "js_join": "ordinary JS array of 1000 line strings + join('') + wrapper",
                "js_flat": "flat JS string concatenation loop + wrapper",
                "js_buffer": "efficient stock JS writing bytes into reusable Buffer then Buffer.toString('latin1')",
            },
            "engine": {
                "binary_name": engine.name,
                "binary_sha256": sha256_file(engine),
                "node_version": first.get("node"),
                "napi_version": first.get("napi"),
            },
            "scenarios": results,
            "comparisons": comparisons,
            "advantages": {
                "pss_advantage_cases": len(advantages_pss),
                "time_advantage_cases": len(advantages_time),
                "total_comparisons": sum(1 for c in comparisons if c.get("ok")),
                "all_pss_advantage": len(advantages_pss) == sum(1 for c in comparisons if c.get("ok")),
                "all_time_advantage": len(advantages_time) == sum(1 for c in comparisons if c.get("ok")),
            },
            "limits": [
                "Owned synthetic fixed-format fixture only; not arbitrary JS formatting or model output; no Copilot injection or substitution authorized.",
                "ASCII/Latin1 external string via Box<[u8]>; native generates directly into final slice (one output-byte write charged), no file and no intermediate JS string.",
                "JS control copy charges count line strings + final output (join/flat) or Buffer write + Buffer.toString copy (js_buffer); engine-internal rope/temporary copies not separately observable.",
                "Native live bytes are the addon's atomic Box allocation accounting (peak sampled); cap is 40 MiB process-wide.",
                "650 unique turns are verified by distinct ENDREPLY turn markers here; distinct SHA-256 hashes and exact JS join/Buffer/viewport equivalence are additionally verified by tests/verify_hashes.cjs.",
                "One fresh process per scenario on a shared host; no balanced repeated blocks or production/live-release claim.",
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
