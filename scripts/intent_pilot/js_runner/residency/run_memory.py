#!/usr/bin/env python3
"""Run the J7-J9 synthetic eager-vs-lazy residency experiment."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import statistics
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

from generate_dataset import create_dataset
from proc_sampler import idle_median, run_sampled, summarize_samples

ROOT = Path(__file__).resolve().parent
JS_RUNNER = ROOT.parent
INTENT_PILOT = JS_RUNNER.parent
DEFAULT_HOST = JS_RUNNER / "host" / "target" / "release" / "ozma-js"
DEFAULT_SESSION_STORE = INTENT_PILOT / "claude_bench" / "acquire" / "session_store"
DEFAULT_NODE22 = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node"
)
DEFAULT_BUN = Path(
    "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun"
)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def median_or_none(values):
    values = [value for value in values if value is not None]
    if not values:
        return None
    return round(statistics.median(values), 3)


def build_configurations(args):
    configs = []
    host = args.host.resolve()
    if not host.is_file():
        raise FileNotFoundError(f"ozma-js host not found at {host}")
    configs.append(
        {
            "id": "ozma-js_default",
            "runtime": "ozma-js",
            "label": "ozma-js (embedded Node 22, default V8)",
            "binary": host,
            "flags": [],
        }
    )
    configs.append(
        {
            "id": "ozma-js_optimize-for-size",
            "runtime": "ozma-js",
            "label": "ozma-js (embedded Node 22, --optimize-for-size)",
            "binary": host,
            "flags": ["--optimize-for-size"],
        }
    )
    node22 = args.node22.resolve()
    if node22.is_file():
        configs.append(
            {
                "id": "node22_default",
                "runtime": "node22",
                "label": "Node 22 control (default V8)",
                "binary": node22,
                "flags": [],
            }
        )
        configs.append(
            {
                "id": "node22_optimize-for-size",
                "runtime": "node22",
                "label": "Node 22 control (--optimize-for-size)",
                "binary": node22,
                "flags": ["--optimize-for-size"],
            }
        )
    bun = args.bun.resolve()
    if bun.is_file():
        configs.append(
            {
                "id": "bun_default",
                "runtime": "bun",
                "label": "Bun control (JavaScriptCore, default)",
                "binary": bun,
                "flags": [],
            }
        )
    return configs


def run_worker(config, mode, args, work_dir, addon_path):
    home = work_dir / "home"
    tmp = work_dir / "tmp"
    cwd = work_dir / "cwd"
    for directory in (home, tmp, cwd):
        directory.mkdir(parents=True, exist_ok=True)
    env = {
        "HOME": str(home),
        "TMPDIR": str(tmp),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TZ": "UTC",
    }
    command = [
        str(config["binary"]),
        *config["flags"],
        str(ROOT / "scroll.cjs"),
        "--mode",
        mode,
        "--input",
        str(args.input),
        "--transcript",
        str(args.transcript),
        "--addon",
        str(addon_path),
        "--viewport-size",
        str(args.viewport_size),
        "--viewports",
        str(args.viewports),
        "--passes",
        str(args.passes),
        "--idle-ms",
        str(args.idle_ms),
    ]
    sampled = run_sampled(command, env=env, cwd=cwd, poll_interval=args.poll_interval)
    if sampled["returncode"] != 0:
        raise RuntimeError(
            f"{config['id']} {mode} failed ({sampled['returncode']}):\n"
            f"stdout:\n{sampled['stdout']}\nstderr:\n{sampled['stderr']}"
        )
    results = []
    for line in sampled["stdout"].splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            continue
        if value.get("event") == "result":
            results.append(value)
    if len(results) != 1:
        raise RuntimeError(
            f"{config['id']} {mode} expected one result line, got {len(results)}"
        )
    worker = results[0]
    samples = sampled["samples"]
    memory_summary = summarize_samples(samples)
    return {
        "config": config["id"],
        "runtime": config["runtime"],
        "label": config["label"],
        "flags": config["flags"],
        "mode": mode,
        "repeat": args.current_repeat,
        "parent_duration_ms": sampled["duration_ms"],
        "parent_memory": {
            "peak": memory_summary["peak"],
            "idle": {
                "baseline": idle_median(samples, "baseline"),
                "loaded_idle": idle_median(samples, "loaded_idle"),
                "scrolled_idle": idle_median(samples, "scrolled_idle"),
            },
            "by_phase": memory_summary["by_phase"],
            "sample_count": memory_summary["sample_count"],
        },
        "worker": worker,
        "parent_stderr": sampled["stderr"].strip(),
    }


def summarize_run(run):
    worker = run["worker"]
    idle = run["parent_memory"]["idle"]
    peak = run["parent_memory"]["peak"]
    scroll = worker["scroll"]
    return {
        "config": run["config"],
        "mode": run["mode"],
        "runtime": worker["runtime"],
        "baseline_idle_pss_kb": (idle["baseline"] or {}).get("pss_kb"),
        "baseline_idle_rss_kb": (idle["baseline"] or {}).get("rss_kb"),
        "loaded_idle_pss_kb": (idle["loaded_idle"] or {}).get("pss_kb"),
        "loaded_idle_rss_kb": (idle["loaded_idle"] or {}).get("rss_kb"),
        "scrolled_idle_pss_kb": (idle["scrolled_idle"] or {}).get("pss_kb"),
        "scrolled_idle_rss_kb": (idle["scrolled_idle"] or {}).get("rss_kb"),
        "peak_pss_kb": peak["pss_kb"],
        "peak_rss_kb": peak["rss_kb"],
        "peak_rss_hwm_kb": peak["rss_hwm_kb"],
        "self_rss_hwm_kb": worker["self_memory"]["finish"]["rss_hwm_kb"],
        "load_or_open_ms": round(worker["load_or_open_ms"], 3),
        "scroll_wall_ms": scroll["wall_ms"],
        "fetch_ms_total": scroll["fetch_ms_total"],
        "viewport_total_ms_median": scroll["viewport_total_ms_median"],
        "viewport_total_ms_p95": scroll["viewport_total_ms_p95"],
        "us_per_message_fetch": scroll["us_per_message_fetch"],
        "us_per_message_total": scroll["us_per_message_total"],
        "addon_read_calls": scroll["addon_read_calls"],
        "bytes_materialized_scroll": scroll["bytes_materialized_scroll"],
        "max_viewport_bytes": scroll["max_viewport_bytes"],
        "retained_viewport_bytes": worker.get("retained_viewport_bytes"),
        "overall_viewport_digest": scroll["overall_viewport_digest"],
    }


def aggregate_runs(runs, configs):
    summaries = []
    for config in configs:
        for mode in ("eager", "lazy"):
            selected = [
                run
                for run in runs
                if run["config"] == config["id"] and run["mode"] == mode
            ]
            if not selected:
                continue
            row = {key: [] for key in (
                "baseline_idle_pss_kb",
                "baseline_idle_rss_kb",
                "loaded_idle_pss_kb",
                "loaded_idle_rss_kb",
                "scrolled_idle_pss_kb",
                "scrolled_idle_rss_kb",
                "peak_pss_kb",
                "peak_rss_kb",
                "peak_rss_hwm_kb",
                "self_rss_hwm_kb",
                "load_or_open_ms",
                "scroll_wall_ms",
                "fetch_ms_total",
                "viewport_total_ms_median",
                "viewport_total_ms_p95",
                "us_per_message_fetch",
                "us_per_message_total",
                "addon_read_calls",
                "bytes_materialized_scroll",
                "max_viewport_bytes",
                "retained_viewport_bytes",
            )}
            for run in selected:
                summary = summarize_run(run)
                for key in row:
                    row[key].append(summary[key])
            summaries.append(
                {
                    "config": config["id"],
                    "mode": mode,
                    "runtime": selected[0]["worker"]["runtime"],
                    "flags": selected[0]["flags"],
                    "repeats": len(selected),
                    **{key: median_or_none(values) for key, values in row.items()},
                    "overall_viewport_digest": selected[0]["worker"]["scroll"][
                        "overall_viewport_digest"
                    ],
                }
            )
    return summaries


def verify_parity(runs, dataset):
    failures = []
    reference_digest = None
    reference_viewports = None
    for run in runs:
        worker = run["worker"]
        scroll = worker["scroll"]
        digest = scroll["overall_viewport_digest"]
        viewports = [record["digest"] for record in scroll["viewport_records"]]
        if reference_digest is None:
            reference_digest = digest
            reference_viewports = viewports
        elif digest != reference_digest or viewports != reference_viewports:
            failures.append(f"{run['config']}/{run['mode']} viewport digest mismatch")
        checks = scroll["checks"]
        if not checks["all_messages_1000_lines"] or not checks["all_markers_matched"]:
            failures.append(f"{run['config']}/{run['mode']} message validation failed")
        if not checks["bounded_reads_only"]:
            failures.append(f"{run['config']}/{run['mode']} unexpected addon read count")
        if not checks["per_viewport_bytes_below_full_payload"]:
            failures.append(f"{run['config']}/{run['mode']} viewport exceeded payload bound")
        if not worker["checks"]["record_count_650"]:
            failures.append(f"{run['config']}/{run['mode']} record count mismatch")
        if not worker["checks"]["retained_viewport_bounded"]:
            failures.append(f"{run['config']}/{run['mode']} retained viewport not bounded")
        if run["mode"] == "lazy":
            expected_bytes = dataset["transcript_bytes"]
            if worker["stats"]["records"] != 650 or worker["stats"]["bytes"] != expected_bytes:
                failures.append(f"{run['config']}/lazy transcript stats mismatch")
    return {
        "all_runs_match": not failures,
        "failures": failures,
        "transcript_sha256": dataset["transcript_sha256"],
        "overall_viewport_digest": reference_digest,
        "viewport_digests": reference_viewports,
        "runs_checked": len(runs),
        "lines_per_message": 1000,
        "digest_covers_same_transcript_across_eager_lazy_and_runtimes": not failures,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "results" / "memory.json")
    parser.add_argument("--host", type=Path, default=DEFAULT_HOST)
    parser.add_argument("--session-store", type=Path, default=DEFAULT_SESSION_STORE)
    parser.add_argument("--node22", type=Path, default=DEFAULT_NODE22)
    parser.add_argument("--bun", type=Path, default=DEFAULT_BUN)
    parser.add_argument("--repeats", type=int, default=2)
    parser.add_argument("--viewport-size", type=int, default=12)
    parser.add_argument("--viewports", type=int, default=12)
    parser.add_argument("--passes", type=int, default=2)
    parser.add_argument("--idle-ms", type=int, default=300)
    parser.add_argument("--poll-interval", type=float, default=0.003)
    parser.add_argument("--keep-work", action="store_true")
    args = parser.parse_args()

    session_store = args.session_store.resolve()
    addon_path = session_store / "session_store.node"
    if not addon_path.is_file():
        raise FileNotFoundError(f"session_store addon not found at {addon_path}")
    addon_sha_before = sha256_file(addon_path)
    host_sha = sha256_file(args.host.resolve())
    builder = session_store / "target" / "release" / "session-store-build"
    builder_sha = sha256_file(builder) if builder.is_file() else None

    base = Path("/tmp/opencode")
    if not base.is_dir():
        base = Path(tempfile.gettempdir())
    temp_root = Path(tempfile.mkdtemp(prefix="ozma-js-residency-", dir=str(base)))
    work_dir = temp_root / "work"
    try:
        dataset = create_dataset(session_store, work_dir)
        args.input = work_dir / "turns.jsonl"
        args.transcript = work_dir / "turns.transcript"
        configs = build_configurations(args)
        runs = []
        for repeat in range(1, args.repeats + 1):
            args.current_repeat = repeat
            for config in configs:
                for mode in ("eager", "lazy"):
                    run_dir = temp_root / f"run-{repeat}-{config['id']}-{mode}"
                    run_dir.mkdir(parents=True, exist_ok=True)
                    print(
                        f"[residency] repeat {repeat}/{args.repeats} "
                        f"{config['id']} {mode}",
                        file=sys.stderr,
                        flush=True,
                    )
                    runs.append(
                        run_worker(config, mode, args, run_dir, addon_path)
                    )
        parity = verify_parity(runs, dataset)
        addon_sha_after = sha256_file(addon_path)
        addon_unchanged = addon_sha_before == addon_sha_after
        if not parity["all_runs_match"]:
            raise RuntimeError(f"parity failures: {parity['failures']}")
        if not addon_unchanged:
            raise RuntimeError("session_store addon digest changed during run")
        report = {
            "schema": "ozma.js_runner.residency.memory/1",
            "scope": "J7-J9 synthetic only; not Copilot history; host compatibility fallback",
            "generated_at": datetime.now(timezone.utc).isoformat(),
            "environment": {
                "platform": platform.platform(),
                "machine": platform.machine(),
                "cpu_count": os.cpu_count(),
                "sampling": {
                    "source": "/proc/<pid>/smaps_rollup and /proc/<pid>/status",
                    "poll_interval_ms": round(args.poll_interval * 1000, 2),
                    "idle_window_ms": args.idle_ms,
                },
            },
            "artifacts": {
                "host": str(args.host.resolve()),
                "host_sha256": host_sha,
                "session_store_addon": str(addon_path),
                "session_store_addon_sha256": addon_sha_before,
                "session_store_addon_unchanged": addon_unchanged,
                "session_store_builder_sha256": builder_sha,
            },
            "dataset": {key: value for key, value in dataset.items() if not key.endswith("_path")},
            "parameters": {
                "repeats": args.repeats,
                "viewport_size": args.viewport_size,
                "viewports_per_pass": args.viewports,
                "passes": args.passes,
                "viewport_starts": runs[0]["worker"]["viewport_starts"],
                "viewports_total_per_run": runs[0]["worker"]["scroll"]["viewports_total"],
                "messages_materialized_per_run": runs[0]["worker"]["scroll"][
                    "messages_materialized"
                ],
            },
            "configurations": [
                {
                    "id": config["id"],
                    "runtime": config["runtime"],
                    "label": config["label"],
                    "binary": str(config["binary"]),
                    "flags": config["flags"],
                }
                for config in configs
            ],
            "summary": aggregate_runs(runs, configs),
            "parity": parity,
            "runs": runs,
        }
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(json.dumps({
            "output": str(args.output),
            "dataset": report["dataset"],
            "parity": {key: parity[key] for key in (
                "all_runs_match",
                "overall_viewport_digest",
                "runs_checked",
            )},
            "summary": [
                {
                    key: row[key]
                    for key in (
                        "config",
                        "mode",
                        "loaded_idle_pss_kb",
                        "scrolled_idle_pss_kb",
                        "peak_pss_kb",
                        "peak_rss_kb",
                        "scroll_wall_ms",
                        "us_per_message_fetch",
                        "addon_read_calls",
                    )
                }
                for row in report["summary"]
            ],
        }, indent=2))
    finally:
        if args.keep_work:
            print(f"kept work dir: {temp_root}", file=sys.stderr)
        else:
            shutil.rmtree(temp_root, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
