#!/usr/bin/env python3
"""Run the F1/F7 owned JS-host attribution experiment and write report.json."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
HOST = HERE / "host.mjs"
DEFAULT_BUN = Path(
    "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun"
)
SCHEMA = "ozma.claude_bench.acquire.attribution/1"
HOST_SCHEMA = "ozma.claude_bench.acquire.attribution.host/1"
CASES = [
    "raw_strings",
    "parsed_messages",
    "token_arrays",
    "layout_rows",
    "viewport_only",
]
FULL_CASES = CASES[:-1]
BODIES = ["plain_text", "code_block", "tool_result_json"]
ALLOC_REPS = ["raw_string", "message_objects", "token_arrays", "layout_rows"]
MIB = 1024 * 1024


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def tool_version(binary: Path, flag: str) -> str:
    proc = subprocess.run(
        [str(binary), flag],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return proc.stdout.strip()


def make_prompt(turn: int) -> str:
    return f"CTXMARK_{turn:04d} generate a sample"


def make_response(turn: int, lines: int) -> str:
    end = f"ENDREPLY{turn:04d}"
    if turn == 0:
        return end
    body = "".join(
        f'const record_{turn}_{j} = {{name:"sample", count:{j * 13}}};\n'
        for j in range(lines)
    )
    return f"```ts\n{body}```\n{end}"


def checkpoint_turns(turns: int, every: int) -> list[int]:
    return sorted({t for t in range(turns + 1) if t % every == 0 or t == turns})


def reference_workload(
    turns: int, lines: int, checkpoints: list[int]
) -> dict:
    """Independent Python reference matching acquire/terminal.py's reply shape."""
    checkpoint_set = set(checkpoints)
    transcript_hash = hashlib.sha256()
    transcript_bytes = 0
    total_response_bytes = 0
    total_response_lines = 0
    total_code_blocks = 0
    total_code_lines = 0
    checkpoint_facts: dict[str, dict] = {}
    for turn in range(turns + 1):
        prompt = make_prompt(turn)
        response = make_response(turn, lines)
        prompt_bytes = prompt.encode("utf-8")
        response_bytes = response.encode("utf-8")
        response_line_count = response.count("\n") + 1
        code_blocks = 0 if turn == 0 else 1
        code_lines = 0 if turn == 0 else lines
        if turn in checkpoint_set:
            checkpoint_facts[str(turn)] = {
                "response_digest": hashlib.sha256(response_bytes).hexdigest(),
                "response_bytes": len(response_bytes),
                "response_lines": response_line_count,
                "code_blocks": code_blocks,
                "code_lines": code_lines,
            }
        transcript_hash.update(prompt_bytes)
        transcript_hash.update(b"\n")
        transcript_hash.update(response_bytes)
        transcript_hash.update(b"\n")
        transcript_bytes += len(prompt_bytes) + 1 + len(response_bytes) + 1
        total_response_bytes += len(response_bytes)
        total_response_lines += response_line_count
        total_code_blocks += code_blocks
        total_code_lines += code_lines
    return {
        "generator": "python independent reference; same reply shape as acquire/terminal.py",
        "transcript_digest": transcript_hash.hexdigest(),
        "transcript_bytes": transcript_bytes,
        "totals": {
            "response_bytes": total_response_bytes,
            "response_lines": total_response_lines,
            "code_blocks": total_code_blocks,
            "code_lines": total_code_lines,
        },
        "checkpoint_turn_facts": checkpoint_facts,
    }


def host_env() -> dict[str, str]:
    return {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": "/tmp/opencode",
        "TMPDIR": "/tmp/opencode",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "TZ": "UTC",
        "NODE_OPTIONS": "",
    }


def run_host(
    runtime: str, binary: Path, args: list[str], timeout: float
) -> tuple[dict, float, list[str]]:
    command = [str(binary), "--expose-gc", str(HOST), *args]
    started = time.monotonic()
    proc = subprocess.run(
        command,
        cwd=HERE,
        env=host_env(),
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
    )
    elapsed = time.monotonic() - started
    if proc.returncode != 0:
        raise RuntimeError(
            f"{runtime} host failed ({proc.returncode}): {' '.join(command)}\n"
            f"stdout:\n{proc.stdout[-4000:]}\nstderr:\n{proc.stderr[-8000:]}"
        )
    try:
        result = json.loads(proc.stdout)
    except json.JSONDecodeError as error:
        raise RuntimeError(
            f"{runtime} host emitted invalid JSON: {error}\n"
            f"stdout:\n{proc.stdout[-4000:]}\nstderr:\n{proc.stderr[-4000:]}"
        ) from error
    return result, elapsed, command


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def validate_retention_result(
    result: dict,
    runtime: str,
    case: str,
    params: dict,
    reference: dict,
) -> None:
    require(result.get("schema") == HOST_SCHEMA, f"{runtime}/{case}: schema")
    require(result.get("mode") == "retention", f"{runtime}/{case}: mode")
    require(result["runtime"]["runtime"] == runtime, f"{runtime}/{case}: runtime tag")
    expected_params = {
        "case": case,
        "turns": params["turns"],
        "lines": params["lines"],
        "width": params["width"],
        "viewportHeight": params["viewport"],
        "checkpointEvery": params["checkpoint_every"],
    }
    require(result.get("params") == expected_params, f"{runtime}/{case}: params")
    turns = params["turns"]
    require(result["turns_processed"] == turns + 1, f"{runtime}/{case}: turns_processed")
    require(result["turns_verified"] == turns + 1, f"{runtime}/{case}: turns_verified")
    require(
        all(result["checks"].values()),
        f"{runtime}/{case}: failed internal checks {result['checks']}",
    )
    require(
        result["transcript_digest"] == reference["transcript_digest"],
        f"{runtime}/{case}: transcript digest does not match Python reference",
    )
    require(
        result["transcript_bytes"] == reference["transcript_bytes"],
        f"{runtime}/{case}: transcript bytes do not match Python reference",
    )
    require(result["totals"] == reference["totals"], f"{runtime}/{case}: totals")
    if case in FULL_CASES:
        require(result["reconstruction_mode"] == "retained", f"{runtime}/{case}: mode")
        require(
            result["reconstructed_transcript_digest"] == reference["transcript_digest"],
            f"{runtime}/{case}: retained reconstruction digest",
        )
        require(
            result["reconstructed_transcript_bytes"] == reference["transcript_bytes"],
            f"{runtime}/{case}: retained reconstruction bytes",
        )
    else:
        require(result["reconstruction_mode"] == "streaming", f"{runtime}/{case}: mode")
        require(
            result["reconstructed_transcript_digest"] is None
            and result["reconstructed_transcript_bytes"] is None,
            f"{runtime}/{case}: viewport must not claim retained transcript",
        )

    samples = result.get("samples", [])
    expected_turns = checkpoint_turns(turns, params["checkpoint_every"])
    require(
        [sample["turn"] for sample in samples] == expected_turns,
        f"{runtime}/{case}: checkpoint turns {[s['turn'] for s in samples]}",
    )
    for sample in samples:
        turn = sample["turn"]
        facts = reference["checkpoint_turn_facts"][str(turn)]
        for key in (
            "response_digest",
            "response_bytes",
            "response_lines",
            "code_blocks",
            "code_lines",
        ):
            require(
                sample[key] == facts[key],
                f"{runtime}/{case} turn {turn}: {key} mismatch",
            )
        memory = sample["memory"]
        require(isinstance(memory["heap_used_bytes"], int), "heap_used_bytes")
        require(isinstance(memory["heap_live_bytes"], int), "heap_live_bytes")
        require(isinstance(memory["rss_bytes"], int), "rss_bytes")
        require(
            isinstance(memory["smaps_rollup"]["rss_kib"], int)
            and isinstance(memory["smaps_rollup"]["pss_kib"], int),
            f"{runtime}/{case} turn {turn}: smaps_rollup",
        )
        retained = sample["retained"]
        expected_turns_so_far = turn + 1
        if case == "raw_strings":
            require(
                retained["chunks"] == expected_turns_so_far * 2,
                f"{runtime}/{case} turn {turn}: raw chunks",
            )
        elif case == "parsed_messages":
            require(
                retained["messages"] == expected_turns_so_far * 2,
                f"{runtime}/{case} turn {turn}: parsed messages",
            )
        elif case == "token_arrays":
            require(
                retained["messages"] == expected_turns_so_far * 2,
                f"{runtime}/{case} turn {turn}: token messages",
            )
            expected_code_lines = turn * params["lines"]
            require(
                retained["token_lines"] == expected_code_lines,
                f"{runtime}/{case} turn {turn}: token line count",
            )
            require(
                retained["tokens"] == expected_code_lines * 17,
                f"{runtime}/{case} turn {turn}: token count",
            )
        elif case == "layout_rows":
            require(retained["rows"] > 0, f"{runtime}/{case} turn {turn}: layout rows")
        elif case == "viewport_only":
            require(
                0 < retained["ring_rows"] <= params["viewport"],
                f"{runtime}/{case} turn {turn}: viewport ring not bounded",
            )
    require(samples[-1]["turn"] == turns, f"{runtime}/{case}: final checkpoint")


def validate_alloc_result(
    result: dict,
    runtime: str,
    body: str,
    rep: str,
    target_bytes: int,
) -> None:
    require(result.get("schema") == HOST_SCHEMA, f"{runtime}/{body}/{rep}: schema")
    require(result.get("mode") == "alloc", f"{runtime}/{body}/{rep}: mode")
    require(result["runtime"]["runtime"] == runtime, f"{runtime}/{body}/{rep}: runtime")
    require(result["body"] == body, f"{runtime}/{body}/{rep}: body")
    require(result["rep"] == rep, f"{runtime}/{body}/{rep}: rep")
    require(result["target_bytes"] == target_bytes, f"{runtime}/{body}/{rep}: target")
    require(result["verified"] is True, f"{runtime}/{body}/{rep}: verification flag")
    require(
        result["reconstructed_payload_digest"] == result["payload_digest"],
        f"{runtime}/{body}/{rep}: reconstructed digest",
    )
    require(result["payload_bytes"] > 0, f"{runtime}/{body}/{rep}: payload bytes")
    for key in ("baseline_after_gc", "peak_pre_gc", "retained_after_gc"):
        snapshot = result[key]
        require(isinstance(snapshot["heap_used_bytes"], int), f"{key}.heap_used_bytes")
        require(isinstance(snapshot["heap_live_bytes"], int), f"{key}.heap_live_bytes")
        require(isinstance(snapshot["rss_bytes"], int), f"{key}.rss_bytes")
        require(
            isinstance(snapshot["smaps_rollup"]["rss_kib"], int)
            and isinstance(snapshot["smaps_rollup"]["pss_kib"], int),
            f"{key}.smaps_rollup",
        )
    require(
        isinstance(result["retained_amplification"], (int, float))
        and result["retained_amplification"] > 0,
        f"{runtime}/{body}/{rep}: retained ratio",
    )
    require(
        isinstance(result["peak_rss_growth_amplification"], (int, float)),
        f"{runtime}/{body}/{rep}: peak rss ratio",
    )


def summarize_retention(result: dict, runtime: str, case: str) -> dict:
    samples = result["samples"]
    first = samples[0]
    last = samples[-1]
    final_memory = last["memory"]
    peak_pss = max(s["memory"]["smaps_rollup"]["pss_kib"] for s in samples)
    peak_rss = max(s["memory"]["rss_bytes"] for s in samples)
    response_bytes = result["totals"]["response_bytes"]
    return {
        "runtime": runtime,
        "case": case,
        "reconstruction_mode": result["reconstruction_mode"],
        "turns_verified": result["turns_verified"],
        "checkpoint_turns": result["checkpoint_turns"],
        "final_live_heap_bytes": final_memory["heap_used_bytes"],
        "final_live_heap_mib": round(final_memory["heap_used_bytes"] / MIB, 3),
        "final_heap_live_counter_bytes": final_memory["heap_live_bytes"],
        "final_rss_mib": round(final_memory["rss_bytes"] / MIB, 3),
        "final_pss_kib": final_memory["smaps_rollup"]["pss_kib"],
        "final_pss_mib": round(final_memory["smaps_rollup"]["pss_kib"] / 1024, 3),
        "peak_sampled_pss_mib": round(peak_pss / 1024, 3),
        "peak_sampled_rss_mib": round(peak_rss / MIB, 3),
        "turn0_live_heap_mib": round(first["memory"]["heap_used_bytes"] / MIB, 3),
        "heap_growth_from_turn0_bytes": (
            final_memory["heap_used_bytes"] - first["memory"]["heap_used_bytes"]
        ),
        "heap_growth_from_turn0_mib": round(
            (final_memory["heap_used_bytes"] - first["memory"]["heap_used_bytes"])
            / MIB,
            3,
        ),
        "response_payload_bytes": response_bytes,
        "final_heap_over_response_payload": round(
            final_memory["heap_used_bytes"] / response_bytes, 3
        ),
        "final_retained": last["retained"],
        "elapsed_ms": result["elapsed_ms"],
    }


def summarize_alloc(result: dict) -> dict:
    return {
        "runtime": result["runtime"]["runtime"],
        "body": result["body"],
        "rep": result["rep"],
        "payload_bytes": result["payload_bytes"],
        "payload_digest": result["payload_digest"],
        "heap_metric": result["heap_metric"],
        "baseline_live_heap_bytes": result["baseline_after_gc"]["heap_live_bytes"],
        "peak_pre_gc_live_heap_bytes": result["peak_pre_gc"]["heap_live_bytes"],
        "retained_after_gc_live_heap_bytes": result["retained_after_gc"]["heap_live_bytes"],
        "live_heap_peak_delta_bytes": result["live_heap_peak_delta_bytes"],
        "live_heap_retained_delta_bytes": result["live_heap_retained_delta_bytes"],
        "retained_amplification": round(result["retained_amplification"], 6),
        "pre_gc_growth_amplification": round(
            result["pre_gc_growth_amplification"], 6
        ),
        "peak_rss_growth_amplification": round(
            result["peak_rss_growth_amplification"], 6
        ),
        "rss_peak_delta_bytes": result["rss_peak_delta_bytes"],
        "pss_retained_delta_kib": result["pss_retained_delta_kib"],
    }


def main() -> None:
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--node", type=Path, default=shutil.which("node"))
    cli.add_argument("--bun", type=Path, default=DEFAULT_BUN)
    cli.add_argument("--turns", type=int, default=650)
    cli.add_argument("--lines", type=int, default=1000)
    cli.add_argument("--width", type=int, default=120)
    cli.add_argument("--viewport", type=int, default=40)
    cli.add_argument("--checkpoint-every", type=int, default=100)
    cli.add_argument("--target-bytes", type=int, default=1048576)
    cli.add_argument("--timeout", type=float, default=600.0)
    cli.add_argument("--output", type=Path, default=HERE / "report.json")
    cli.add_argument("--skip-retention", action="store_true")
    cli.add_argument("--skip-allocation", action="store_true")
    args = cli.parse_args()

    if args.node is None:
        cli.error("node executable not found on PATH; pass --node")
    node = Path(args.node).resolve()
    bun = Path(args.bun).resolve()
    require(node.is_file(), f"node binary missing: {node}")
    require(bun.is_file(), f"bun binary missing: {bun}")

    node_version = tool_version(node, "--version")
    bun_version = tool_version(bun, "--version")
    require(node_version.startswith("v20."), f"expected Node 20, got {node_version}")
    require(bun_version == "1.5.0", f"expected Bun 1.5.0, got {bun_version}")

    checkpoints = checkpoint_turns(args.turns, args.checkpoint_every)
    reference = reference_workload(args.turns, args.lines, checkpoints)
    params = {
        "turns": args.turns,
        "lines": args.lines,
        "width": args.width,
        "viewport": args.viewport,
        "checkpoint_every": args.checkpoint_every,
        "checkpoint_turns": checkpoints,
    }

    environment = {
        "node": {
            "binary": str(node),
            "version": node_version,
            "sha256": sha256_file(node),
        },
        "bun": {
            "binary": str(bun),
            "version": bun_version,
            "sha256": sha256_file(bun),
        },
        "host_flags": ["--expose-gc"],
        "host_script": str(HOST.relative_to(HERE)),
        "gc": "two full global.gc() calls for Node; two Bun.gc(true) calls for Bun when fallback used",
        "host_env": host_env(),
        "kernel": os.uname().release,
        "machine": os.uname().machine,
    }

    binaries = {"node": node, "bun": bun}
    retention_cases: dict[str, dict[str, dict]] = {}
    retention_parity: dict = {}
    retention_summary: list[dict] = []
    allocation_cells: list[dict] = []
    allocation_summary: list[dict] = []
    allocation_parity: dict = {}

    if not args.skip_retention:
        all_results = []
        for runtime in ("node", "bun"):
            retention_cases[runtime] = {}
            for case in CASES:
                result, elapsed, _command = run_host(
                    runtime,
                    binaries[runtime],
                    [
                        "--mode",
                        "retention",
                        "--case",
                        case,
                        "--turns",
                        str(args.turns),
                        "--lines",
                        str(args.lines),
                        "--width",
                        str(args.width),
                        "--viewport",
                        str(args.viewport),
                        "--checkpoint-every",
                        str(args.checkpoint_every),
                    ],
                    args.timeout,
                )
                validate_retention_result(result, runtime, case, params, reference)
                result["runner_elapsed_ms"] = round(elapsed * 1000, 3)
                retention_cases[runtime][case] = result
                retention_summary.append(summarize_retention(result, runtime, case))
                all_results.append((runtime, case, result))
                last = result["samples"][-1]["memory"]
                print(
                    f"retention {runtime:4s} {case:16s} "
                    f"{elapsed:6.2f}s heap={last['heap_used_bytes'] / MIB:7.2f}MiB "
                    f"pss={last['smaps_rollup']['pss_kib'] / 1024:7.2f}MiB "
                    f"turns={result['turns_verified']}",
                    flush=True,
                )

        transcript_digests = sorted({r["transcript_digest"] for _, _, r in all_results})
        transcript_bytes = sorted({r["transcript_bytes"] for _, _, r in all_results})
        turn_chains = sorted({r["turn_chain_digest"] for _, _, r in all_results})
        viewport_digests = sorted({r["final_viewport_digest"] for _, _, r in all_results})
        counts_ok = all(r["totals"] == reference["totals"] for _, _, r in all_results)
        turns_ok = all(
            r["turns_verified"] == args.turns + 1 for _, _, r in all_results
        )
        retained_ok = all(
            r["reconstruction_mode"] == "retained"
            and r["reconstructed_transcript_digest"] == reference["transcript_digest"]
            for _, case, r in all_results
            if case in FULL_CASES
        )
        bounded_ok = all(
            all(s["retained"]["ring_rows"] <= args.viewport for s in r["samples"])
            for _, case, r in all_results
            if case == "viewport_only"
        )
        retention_parity = {
            "all_runtimes_and_cases_present": (
                set(retention_cases) == {"node", "bun"}
                and all(set(retention_cases[rt]) == set(CASES) for rt in ("node", "bun"))
            ),
            "all_transcript_digests_equal": len(transcript_digests) == 1,
            "transcript_digests": transcript_digests,
            "all_transcript_bytes_equal": len(transcript_bytes) == 1,
            "transcript_bytes": transcript_bytes,
            "matches_python_reference_digest": transcript_digests
            == [reference["transcript_digest"]],
            "matches_python_reference_bytes": transcript_bytes
            == [reference["transcript_bytes"]],
            "all_counts_match_reference": counts_ok,
            "complete_turn_chain": len(turn_chains) == 1,
            "turn_chain_digests": turn_chains,
            "all_final_viewport_digests_equal": len(viewport_digests) == 1,
            "final_viewport_digests": viewport_digests,
            "all_each_turn_verified": turns_ok,
            "all_full_cases_reconstruct_from_retained_state": retained_ok,
            "viewport_bounded_every_checkpoint": bounded_ok,
            "total_turn_verifications": sum(
                r["turns_verified"] for _, _, r in all_results
            ),
        }
        parity_required = [
            "all_runtimes_and_cases_present",
            "all_transcript_digests_equal",
            "all_transcript_bytes_equal",
            "matches_python_reference_digest",
            "matches_python_reference_bytes",
            "all_counts_match_reference",
            "complete_turn_chain",
            "all_final_viewport_digests_equal",
            "all_each_turn_verified",
            "all_full_cases_reconstruct_from_retained_state",
            "viewport_bounded_every_checkpoint",
        ]
        for key in parity_required:
            require(bool(retention_parity[key]), f"retention parity failed: {key}")

    if not args.skip_allocation:
        for runtime in ("node", "bun"):
            for body in BODIES:
                for rep in ALLOC_REPS:
                    result, elapsed, _command = run_host(
                        runtime,
                        binaries[runtime],
                        [
                            "--mode",
                            "alloc",
                            "--body",
                            body,
                            "--rep",
                            rep,
                            "--target-bytes",
                            str(args.target_bytes),
                        ],
                        args.timeout,
                    )
                    validate_alloc_result(result, runtime, body, rep, args.target_bytes)
                    result["runner_elapsed_ms"] = round(elapsed * 1000, 3)
                    allocation_cells.append(result)
                    allocation_summary.append(summarize_alloc(result))
                    print(
                        f"allocation {runtime:4s} {body:18s} {rep:15s} "
                        f"{elapsed:5.2f}s payload={result['payload_bytes']}B "
                        f"retained={result['retained_amplification']:7.2f}x",
                        flush=True,
                    )

        body_payloads: dict[str, set[tuple[int, str]]] = {
            body: set() for body in BODIES
        }
        for cell in allocation_cells:
            body_payloads[cell["body"]].add(
                (cell["payload_bytes"], cell["payload_digest"])
            )
        allocation_parity = {
            "all_cells_verified": all(cell["verified"] for cell in allocation_cells),
            "payload_identity_per_body": {
                body: [list(item) for item in sorted(items)]
                for body, items in body_payloads.items()
            },
            "payload_digest_matches_across_reps_and_runtimes": all(
                len(items) == 1 for items in body_payloads.values()
            ),
        }
        require(
            allocation_parity["payload_digest_matches_across_reps_and_runtimes"],
            "allocation payload mismatch across reps/runtimes",
        )

    report = {
        "schema": SCHEMA,
        "title": "F1/F7 owned JS-host retained-memory attribution (Node 20 and Bun 1.5.0)",
        "scope": {
            "kind": "owned deterministic JS host experiment; not installed Claude Code or GitHub Copilot",
            "honesty": (
                "No installed Claude/Copilot CLI, terminal UI, model server or upstream "
                "checkout is exercised. These measurements isolate owned JS-host "
                "representations of the same 650-turn generated reply shape."
            ),
            "workload_shape": (
                "acquire/terminal.py: turn 0 replies only ENDREPLY0000; turns 1..650 "
                "reply with one fenced TypeScript block of 1000 generated const record lines "
                "followed by ENDREPLYxxxx. Prompt is CTXMARK_xxxx generate a sample."
            ),
            "cases": {
                "raw_strings": "retains only raw UTF-8 prompt/reply strings in an array",
                "parsed_messages": "retains parsed user/assistant message objects and code/text blocks",
                "token_arrays": "retains parsed blocks plus per-line highlight token arrays",
                "layout_rows": "retains full wrapped layout rows with line/column metadata",
                "viewport_only": "retains only the last viewport-height layout rows in a bounded ring; transcript digest is streamed",
            },
        },
        "params": params,
        "environment": environment,
        "reference": reference,
        "retention": {
            "cases": retention_cases,
            "raw_samples_location": (
                "retention.cases.<runtime>.<case>.samples contains raw per-checkpoint "
                "memory snapshots, digests, counts and retained structure counts"
            ),
            "parity": retention_parity,
            "summary": retention_summary,
        },
        "allocation": {
            "definition": {
                "summary": (
                    "Smaller per-body sub-experiment in separate processes. Payloads are "
                    "generated deterministically to about target_bytes UTF-8 bytes."
                ),
                "retained_amplification": (
                    "(live JS heap after full GC - baseline after full GC) / UTF-8 payload bytes"
                ),
                "heap_metric": (
                    "Node: process.memoryUsage().heapUsed; Bun: bun:jsc heapStats().heapSize "
                    "with process.memoryUsage().heapUsed also recorded after GC. Bun's "
                    "pre-GC heap counter can remain stale until a GC runs."
                ),
                "pre_gc_growth_amplification": (
                    "(pre-GC live-heap counter - baseline) / payload bytes; raw observed "
                    "sample, runtime-reported and not cumulative allocation bytes"
                ),
                "peak_rss_growth_amplification": (
                    "(pre-GC RSS - baseline RSS) / payload bytes; observed committed RSS "
                    "growth including allocator pages"
                ),
                "limitation": (
                    "Node 20 and Bun 1.5.0 expose no portable cumulative allocated-byte "
                    "counter in these owned runs; retained and observed growth ratios are "
                    "reported instead of claiming an allocator trace."
                ),
            },
            "cells": allocation_cells,
            "raw_samples_location": (
                "allocation.cells[].baseline_after_gc / peak_pre_gc / retained_after_gc "
                "contain raw process.memoryUsage() and /proc/self/smaps_rollup samples"
            ),
            "parity": allocation_parity,
            "summary": allocation_summary,
        },
        "raw_samples_index": {
            "retention_checkpoint_count": sum(
                len(r["samples"])
                for runtime_cases in retention_cases.values()
                for r in runtime_cases.values()
            ),
            "allocation_cell_count": len(allocation_cells),
            "note": (
                "Full raw samples are embedded in retention.cases and allocation.cells; "
                "no aggregation replaces the per-checkpoint raw observations."
            ),
        },
    }

    args.output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print(f"wrote {args.output} ({args.output.stat().st_size} bytes)")
    if not args.skip_retention:
        print("retention parity:", json.dumps(retention_parity, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(f"error: {error}", file=sys.stderr)
        raise
