#!/usr/bin/env python3
"""Run the 650x1000 synthetic string residency benchmark in fresh processes."""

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

SCENARIOS = [
    ("stock", "repeated", "retained"),
    ("stock-reuse", "repeated", "retained"),
    ("native", "repeated", "retained"),
    ("stock", "unique", "retained"),
    ("native", "unique", "retained"),
    ("stock", "repeated", "bounded"),
    ("stock-reuse", "repeated", "bounded"),
    ("native", "repeated", "bounded"),
    ("stock", "unique", "bounded"),
    ("native", "unique", "bounded"),
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_scenario(
    engine: Path, script: Path, work_root: Path, scenario: tuple[str, str, str], turns: int
) -> dict:
    impl, content, retention = scenario
    out_path = work_root / f"{impl}-{content}-{retention}.json"
    cmd = [
        str(engine),
        "--expose-gc",
        str(script),
        "--scenario",
        impl,
        "--content",
        content,
        "--retention",
        retention,
        "--turns",
        str(turns),
        "--lines",
        "1000",
        "--line-units",
        "64",
        "--viewport-units",
        "1920",
        "--bounded-turns",
        "8",
        "--out",
        str(out_path),
    ]
    env = os.environ.copy()
    env["OZMA_J12_TMP"] = str(work_root)
    env["TMPDIR"] = str(work_root)
    env["HOME"] = str(work_root)
    env["NO_COLOR"] = "1"
    completed = subprocess.run(
        cmd,
        cwd=str(ROOT),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=240,
        check=False,
    )
    if out_path.is_file():
        try:
            data = json.loads(out_path.read_text())
        except Exception as error:  # noqa: BLE001
            data = {"ok": False, "error": {"name": type(error).__name__, "message": str(error)}}
    else:
        data = {
            "ok": False,
            "error": {
                "name": "MissingScenarioResult",
                "message": f"child exit {completed.returncode}",
            },
        }
    if completed.returncode != 0 and data.get("ok"):
        data["ok"] = False
        data["error"] = {
            "name": "ChildExit",
            "message": f"child exit {completed.returncode}",
        }
    data["child_exit_code"] = completed.returncode
    data["stdout"] = completed.stdout.replace(str(work_root), "<private-tmp>").strip()
    data["stderr"] = completed.stderr.replace(str(work_root), "<private-tmp>").strip()
    if out_path.is_file():
        out_path.unlink()
    return data


def find_result(results: list[dict], impl: str, content: str, retention: str) -> dict:
    for item in results:
        if (
            item.get("scenario") == impl
            and item.get("content") == content
            and item.get("retention") == retention
        ):
            return item
    raise KeyError((impl, content, retention))


def pct_reduction(before: float, after: float) -> float | None:
    if not before:
        return None
    return round((before - after) / before * 100.0, 2)


def build_summary(results: list[dict]) -> dict:
    comparisons = []
    for content in ("repeated", "unique"):
        for retention in ("retained", "bounded"):
            stock = find_result(results, "stock", content, retention)
            native = find_result(results, "native", content, retention)
            if not (stock.get("ok") and native.get("ok")):
                comparisons.append(
                    {"content": content, "retention": retention, "ok": False}
                )
                continue
            stock_peak = stock["peak"]
            native_peak = native["peak"]
            stock_end = stock["end_after_gc"]
            native_end = native["end_after_gc"]
            stock_copies = stock["copies"]
            native_copies = native["copies"]
            comparisons.append(
                {
                    "content": content,
                    "retention": retention,
                    "ok": True,
                    "stock_peak_pss_kib": stock_peak["pss_kib"],
                    "native_peak_pss_kib": native_peak["pss_kib"],
                    "peak_pss_reduction_pct": pct_reduction(
                        stock_peak["pss_kib"], native_peak["pss_kib"]
                    ),
                    "stock_peak_anon_pss_kib": stock_peak["pss_anon_kib"],
                    "native_peak_anon_pss_kib": native_peak["pss_anon_kib"],
                    "peak_anon_pss_reduction_pct": pct_reduction(
                        stock_peak["pss_anon_kib"], native_peak["pss_anon_kib"]
                    ),
                    "stock_peak_file_pss_kib": stock_peak["pss_file_kib"],
                    "native_peak_file_pss_kib": native_peak["pss_file_kib"],
                    "stock_peak_shmem_pss_kib": stock_peak["pss_shmem_kib"],
                    "native_peak_shmem_pss_kib": native_peak["pss_shmem_kib"],
                    "native_sealed_backing_bytes": (native.get("sealed_backing") or {}).get("sealed_mapped_bytes"),
                    "native_sealed_resident_bytes_charged": (native.get("sealed_backing") or {}).get("sealed_resident_bytes_charged"),
                    "native_sealed_copy_bytes": (native.get("sealed_backing") or {}).get("sealed_copy_bytes"),
                    "native_input_fixture_bytes": (native.get("sealed_backing") or {}).get("input_fixture_bytes"),
                    "native_open_copy_pss_shmem_delta_kib": (native.get("open_copy_cost") or {}).get("pss_shmem_delta_kib"),
                    "native_open_copy_pss_delta_kib": (native.get("open_copy_cost") or {}).get("pss_delta_kib"),
                    "native_input_fixture_unchanged_by_open": native.get("input_fixture_unchanged"),
                    "native_content_hashes_verified": (native.get("content_hashes") or {}).get("verified"),
                    "stock_content_hashes_verified": (stock.get("content_hashes") or {}).get("verified"),
                    "stock_peak_heap_used_bytes": stock_peak["heap_used_bytes"],
                    "native_peak_heap_used_bytes": native_peak["heap_used_bytes"],
                    "peak_heap_used_reduction_pct": pct_reduction(
                        stock_peak["heap_used_bytes"], native_peak["heap_used_bytes"]
                    ),
                    "stock_end_after_gc_pss_kib": stock_end["pss_kib"],
                    "native_end_after_gc_pss_kib": native_end["pss_kib"],
                    "end_after_gc_pss_reduction_pct": pct_reduction(
                        stock_end["pss_kib"], native_end["pss_kib"]
                    ),
                    "stock_end_after_release_pss_kib": stock["end_after_release"]["pss_kib"],
                    "native_end_after_release_pss_kib": native["end_after_release"]["pss_kib"],
                    "stock_total_logical_copy_bytes": stock_copies["total_logical_copy_bytes"],
                    "native_total_logical_copy_bytes": native_copies["total_logical_copy_bytes"],
                    "stock_turn_copy_bytes": stock_copies["turn_output_copy_bytes"],
                    "native_turn_copy_bytes": native_copies["turn_output_copy_bytes"],
                    "stock_input_fixture_write_bytes": stock_copies["input_fixture_write_bytes"],
                    "native_input_fixture_write_bytes": native_copies["input_fixture_write_bytes"],
                    "native_sealed_copy_bytes_charged": native_copies["sealed_copy_bytes"],
                    "stock_setup_string_copy_bytes": stock_copies["setup_string_copy_bytes"],
                    "native_setup_string_copy_bytes": native_copies["setup_string_copy_bytes"],
                    "turn_copy_reduction_pct": pct_reduction(
                        stock_copies["turn_output_copy_bytes"],
                        native_copies["turn_output_copy_bytes"],
                    ),
                    "native_backing_file_bytes": native["backing_file_bytes"],
                    "stock_elapsed_turns_ms": stock["elapsed_ms"]["turns"],
                    "native_elapsed_turns_ms": native["elapsed_ms"]["turns"],
                    "stock_elapsed_setup_ms": stock["elapsed_ms"]["setup"],
                    "native_elapsed_setup_ms": native["elapsed_ms"]["setup"],
                    "elapsed_turns_ratio": round(
                        native["elapsed_ms"]["turns"] / stock["elapsed_ms"]["turns"], 3
                    ),
                    "target_25pct_peak_pss_reduction_met": bool(
                        stock_peak["pss_kib"]
                        and pct_reduction(stock_peak["pss_kib"], native_peak["pss_kib"]) >= 25.0
                    ),
                }
            )
    reuse_comparisons = []
    for retention in ("retained", "bounded"):
        stock_reuse = find_result(results, "stock-reuse", "repeated", retention)
        native = find_result(results, "native", "repeated", retention)
        if not (stock_reuse.get("ok") and native.get("ok")):
            reuse_comparisons.append({"retention": retention, "ok": False})
            continue
        stock_peak = stock_reuse["peak"]
        native_peak = native["peak"]
        stock_copies = stock_reuse["copies"]
        native_copies = native["copies"]
        reduction = pct_reduction(stock_peak["pss_kib"], native_peak["pss_kib"])
        reuse_comparisons.append(
            {
                "content": "repeated",
                "retention": retention,
                "ok": True,
                "stock_reuse_peak_pss_kib": stock_peak["pss_kib"],
                "native_peak_pss_kib": native_peak["pss_kib"],
                "native_vs_stock_reuse_pss_reduction_pct": reduction,
                "savings_absent_vs_stock_reuse": bool(
                    native_peak["pss_kib"] >= stock_peak["pss_kib"]
                ),
                "stock_reuse_peak_anon_pss_kib": stock_peak["pss_anon_kib"],
                "native_peak_anon_pss_kib": native_peak["pss_anon_kib"],
                "native_peak_shmem_pss_kib": native_peak["pss_shmem_kib"],
                "native_sealed_resident_bytes_charged": (
                    native.get("sealed_backing") or {}
                ).get("sealed_resident_bytes_charged"),
                "stock_reuse_total_logical_copy_bytes": stock_copies["total_logical_copy_bytes"],
                "native_total_logical_copy_bytes": native_copies["total_logical_copy_bytes"],
                "stock_reuse_elapsed_turns_ms": stock_reuse["elapsed_ms"]["turns"],
                "native_elapsed_turns_ms": native["elapsed_ms"]["turns"],
                "elapsed_turns_ratio": round(
                    native["elapsed_ms"]["turns"] / stock_reuse["elapsed_ms"]["turns"], 3
                ),
            }
        )
    native_items = [item for item in results if item.get("scenario") == "native"]
    return {
        "comparisons": comparisons,
        "repeated_reuse_comparisons": reuse_comparisons,
        "native_copied_flag_total": sum(
            (item.get("addon_stats") or {}).get("copied", 0) for item in native_items
        ),
        "native_engine_copied_units_total": sum(
            (item.get("copies") or {}).get("engine_copied_units_from_api", 0)
            for item in native_items
        ),
        "native_backing_files_released": all(
            (item.get("global_final") or {}).get("mapped_bytes") == 0
            and (item.get("global_final") or {}).get("live_external") == 0
            for item in native_items
        ),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engine", type=Path, default=DEFAULT_ENGINE)
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--turns", type=int, default=650)
    args = parser.parse_args()
    engine = args.engine.resolve()
    if not engine.is_file():
        raise SystemExit(f"engine not found: {engine}")
    TMP_PARENT.mkdir(parents=True, exist_ok=True)
    work_root = Path(tempfile.mkdtemp(prefix="ozma-j12-strings-bench-", dir=str(TMP_PARENT)))
    os.chmod(work_root, 0o700)
    script = ROOT / "bench" / "scenario.cjs"
    results: list[dict] = []
    ok = True
    error = None
    try:
        for scenario in SCENARIOS:
            try:
                item = run_scenario(engine, script, work_root, scenario, args.turns)
            except subprocess.TimeoutExpired:
                item = {
                    "scenario": scenario[0],
                    "content": scenario[1],
                    "retention": scenario[2],
                    "ok": False,
                    "error": {"name": "Timeout", "message": "scenario exceeded 240 s"},
                }
            results.append(item)
            if not item.get("ok"):
                ok = False
            print(
                json.dumps(
                    {
                        "scenario": item.get("scenario"),
                        "content": item.get("content"),
                        "retention": item.get("retention"),
                        "ok": item.get("ok"),
                        "peak_pss_kib": (item.get("peak") or {}).get("pss_kib"),
                        "peak_anon_kib": (item.get("peak") or {}).get("pss_anon_kib"),
                        "peak_file_kib": (item.get("peak") or {}).get("pss_file_kib"),
                        "peak_shmem_kib": (item.get("peak") or {}).get("pss_shmem_kib"),
                        "sealed_resident_bytes_charged": (
                            item.get("sealed_backing") or {}
                        ).get("sealed_resident_bytes_charged"),
                        "peak_heap_used_bytes": (item.get("peak") or {}).get("heap_used_bytes"),
                        "turns_ms": (item.get("elapsed_ms") or {}).get("turns"),
                    }
                ),
                flush=True,
            )
        summary = build_summary(results)
        first = results[0] if results else {}
        payload = {
            "suite": "benchmark",
            "ok": ok,
            "workload": {
                "turns": args.turns,
                "lines_per_turn": 1000,
                "line_units": 64,
                "block_units": 64000,
                "block_bytes": 128000,
                "viewport_units": 1920,
                "bounded_turns": 8,
                "total_logical_content_bytes": args.turns * 128000,
                "synthetic_only": True,
                "sealed_memfd_backings": True,
                "efficient_stock_buffer_to_string": True,
                "repeated_reuse_baseline": True,
                "genuine_unique_hashes_verified": True,
                "no_forced_gc_in_turn_loop": True,
                "measurement": "fresh ozma-js process per scenario; /proc/self/smaps_rollup + process.memoryUsage + v8 heap statistics sampled each turn; one final cleanup gc after turns; sealed backing copy and full resident bytes charged separately",
            },
            "engine": {
                "binary_name": engine.name,
                "binary_sha256": sha256_file(engine),
                "node_version": first.get("node"),
                "napi_version": first.get("napi"),
            },
            "scenarios": results,
            "summary": summary,
            "limits": [
                "Synthetic data only; not an application/live-session measurement.",
                "Prior ordinary-mmap benchmark unique label was invalid: block content repeated every 251 turns (seed modulo 251), and stock used high-allocation String.fromCharCode.apply+concat. Prior results are preserved under results/ordinary-mmap/ and labelled as such.",
                "New runs verify genuinely distinct SHA-256 block hashes for every unique turn, use efficient stock Buffer.toString('utf16le'), and include a repeated single-primitive reuse baseline.",
                "Native sealed memfd copies the whole input fixture on open; the unique 83,200,000-byte backing is charged twice in logical copies (fixture write + sealed memfd copy) and all 83,200,000 bytes are charged as resident shmem pages, including pages never read by the bounded viewport.",
                "PSS_Shmem only reflects shmem pages actually faulted into the process mapping; untouched pages resident in the kernel memfd/page cache are charged separately via sealed_resident_bytes_charged. PSS is not a full accounting of untouched sealed pages.",
                "Native unique backing fixture and sealed memfd are 83,200,000 bytes each; bounded viewport does not shrink either backing.",
                "Process-wide caps are 96 MiB live sealed bytes and 64 live sealed backings; fromString capacity exhaustion returns the original primitive.",
                "V8 external_memory accounting counts every external string by its range length even when ranges share one sealed mapping; use PSS/RSS plus charged sealed resident bytes for actual memory.",
                "One process per scenario on a shared host; no balanced repeated blocks or live-release claims.",
            ],
        }
        args.out.parent.mkdir(parents=True, exist_ok=True)
        temporary = args.out.with_name(f"{args.out.name}.tmp-{os.getpid()}")
        temporary.write_text(json.dumps(payload, indent=2) + "\n")
        os.chmod(temporary, 0o600)
        temporary.replace(args.out)
    except Exception as error_value:  # noqa: BLE001
        ok = False
        error = f"{type(error_value).__name__}: {error_value}"
        print(f"benchmark failed: {error}")
    finally:
        shutil.rmtree(work_root, ignore_errors=True)
    if not ok:
        if error:
            print(error)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
