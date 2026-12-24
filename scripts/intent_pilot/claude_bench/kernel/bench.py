#!/usr/bin/env python3
"""Differential, allocation and timing benchmark for the generated candidate.

The oracle is the unmodified upstream TypeScript module executed by the
supplied Bun binary.  The candidate is the generated Rust library executed
natively with an exact counting allocator.  Both read the same deterministic
workload; parity is checked by byte-for-byte comparison of every output.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import random
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUST_DIR = HERE / "rust"
TS_BENCH = HERE / "ts" / "bench.ts"
DEFAULT_BUN = Path("/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun")
DEFAULT_TS = Path("/tmp/opencode/claude-code-bench/mods/diff/hooks/views/layout/truncate-start/truncate-start.ts")
DEFAULT_TARGET = Path("/tmp/opencode/claude-bench-kernel-target")
RESULTS = HERE / "results"

MAGIC = b"CBKLWL01"
OUT_MAGIC = b"CBKLOUT1"
SEED = 0x5C6
CASE_COUNT = 512
REPEAT = 128


def make_cases() -> list[tuple[str, int]]:
    rng = random.Random(SEED)
    acute = "\u0301"
    fixed = [
        ("", 10),
        ("a", 1),
        ("src/a.ts", 20),
        ("src/a.ts", 11),
        ("very/long/leading/dirs/file.ts", 12),
        ("mods/diff/hooks/views/layout/truncate-start/truncate-start.ts", 24),
        ("src/" + acute * 2_000 + "x.ts", 20),
        ("src/" + acute * 37 + "long-name.ts", 14),
        ("文档/日本語/データ/プロジェクト/ファイル.ts", 10),
        ("src/🎉🎉🎉/🚀-file.ts", 8),
        ("fullwidthＡＢＣ/ＥＦＧ/file.ts", 7),
        ("zero\u200bwidth\u200b/va\u0301ri\u0301ed/file.ts", 9),
        ("a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t/u/v/w/x/y/z/file.ts", 30),
    ]
    ascii_dirs = [
        "src", "mods", "diff", "hooks", "views", "layout", "components", "lib",
        "internal", "services", "packages", "tests", "fixtures", "pane-state",
        "truncate-start", "very-long-directory-name-for-diff-output",
        "a", "build", "dist", "apps", "web", "native",
    ]
    unicode_dirs = [
        "文档", "日本語", "データ", "프로젝트", "café", "naïve", "emoji🎉",
        "fullwidthＡＢ", "combining-e\u0301", "テスト", "한국어", "résumé",
    ]
    stems = [
        "index", "truncate-start", "pane-view", "test-file", "file",
        "very_long_file_name_with_underscores", "日本語ファイル",
        "emoji-🚀-file", "café-menu", "data", "register", "code-blocks-of",
    ]
    suffixes = [".ts", ".tsx", ".js", ".md", ".json", ""]

    def make_path() -> str:
        depth = rng.randint(2, 10)
        parts = []
        for _ in range(depth):
            if rng.random() < 0.22:
                parts.append(rng.choice(unicode_dirs))
            else:
                parts.append(rng.choice(ascii_dirs))
        stem = rng.choice(stems)
        if rng.random() < 0.10:
            stem += "\u0301" * rng.randint(1, 18)
        if rng.random() < 0.08:
            stem += "\u200b"
        parts.append(stem + rng.choice(suffixes))
        path = "/".join(parts)
        if rng.random() < 0.15:
            path = "./" + path
        if rng.random() < 0.12:
            path = "/work/example/project/" + path
        return path

    cases = list(fixed)
    while len(cases) < CASE_COUNT:
        text = make_path()
        # Approximate display cells from code points; enough to give a
        # realistic mix of fitting and truncated paths across Unicode widths.
        approx_width = max(1, len(text))
        if rng.random() < 0.25:
            cells = approx_width + rng.randint(0, 24)
        else:
            cells = rng.randint(1, max(2, min(approx_width - 1, 120)))
        cases.append((text, cells))
    return cases


def write_workload(path: Path, cases: list[tuple[str, int]]) -> None:
    chunks = [MAGIC, struct.pack("<II", REPEAT, len(cases))]
    for text, cells in cases:
        raw = text.encode("utf-8")
        chunks.append(struct.pack("<II", cells, len(raw)))
        chunks.append(raw)
    path.write_bytes(b"".join(chunks))


def parse_outputs(path: Path):
    data = path.read_bytes()
    if data[:8] != OUT_MAGIC:
        raise ValueError(f"bad output magic in {path}")
    (count,) = struct.unpack_from("<I", data, 8)
    at = 12
    outputs = []
    for _ in range(count):
        (length,) = struct.unpack_from("<I", data, at)
        at += 4
        outputs.append(data[at:at + length])
        at += length
    if at != len(data):
        raise ValueError(f"trailing bytes in {path}")
    return outputs


def run_json(command: list[str], env: dict[str, str]) -> tuple[dict, float]:
    start = time.perf_counter()
    proc = subprocess.run(command, env=env, capture_output=True, text=True, check=False)
    wall = time.perf_counter() - start
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(map(str, command))}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    lines = [line for line in proc.stdout.splitlines() if line.strip()]
    if not lines:
        raise RuntimeError(f"no JSON output from {command}")
    return json.loads(lines[-1]), wall


def git_head(path: Path) -> str | None:
    try:
        return subprocess.check_output(
            ["git", "-C", str(path), "rev-parse", "HEAD"], text=True
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def tool_version(command: list[str]) -> str | None:
    try:
        return subprocess.check_output(command, text=True).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def main() -> int:
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--bun", type=Path, default=DEFAULT_BUN)
    cli.add_argument("--ts-source", type=Path, default=DEFAULT_TS)
    cli.add_argument("--passes", type=int, default=5)
    cli.add_argument("--output", type=Path, default=RESULTS / "benchmark.json")
    args = cli.parse_args()
    if args.passes < 1:
        cli.error("--passes must be positive")
    bun = args.bun.resolve()
    ts_source = args.ts_source.resolve()
    if not bun.is_file() or not ts_source.is_file():
        cli.error("bun binary or upstream TypeScript source not found")

    target = Path(os.environ.get("CARGO_TARGET_DIR", str(DEFAULT_TARGET)))
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target)
    subprocess.run(
        ["cargo", "build", "--release", "--offline", "--locked",
         "--manifest-path", str(RUST_DIR / "Cargo.toml")],
        env=env, check=True,
    )
    binary = target / "release" / "kernel-bench"
    if not binary.is_file():
        raise RuntimeError(f"missing built binary {binary}")

    cases = make_cases()
    with tempfile.TemporaryDirectory(prefix="claude-bench-kernel-", dir="/tmp/opencode") as tmp:
        tmp_path = Path(tmp)
        workload_path = tmp_path / "workload.bin"
        write_workload(workload_path, cases)
        workload_sha = hashlib.sha256(workload_path.read_bytes()).hexdigest()

        rust_out = tmp_path / "rust.out"
        bun_out = tmp_path / "bun.out"
        subprocess.run([str(binary), "dump", str(workload_path), str(rust_out)], check=True)
        bun_env = env.copy()
        bun_env["KERNEL_TRUNCATE_TS"] = str(ts_source)
        subprocess.run(
            [str(bun), str(TS_BENCH), "dump", str(workload_path), str(bun_out)],
            env=bun_env, check=True,
        )
        rust_dump_sha = hashlib.sha256(rust_out.read_bytes()).hexdigest()
        bun_dump_sha = hashlib.sha256(bun_out.read_bytes()).hexdigest()
        rust_outputs = parse_outputs(rust_out)
        bun_outputs = parse_outputs(bun_out)
        if rust_outputs != bun_outputs:
            for index, (left, right) in enumerate(zip(rust_outputs, bun_outputs)):
                if left != right:
                    print(
                        f"mismatch at case {index}: text={cases[index][0]!r} "
                        f"cells={cases[index][1]} rust={left!r} bun={right!r}",
                        file=sys.stderr,
                    )
                    break
            print("differential parity failed", file=sys.stderr)
            return 1
        exact_match = True
        borrowed_cases = sum(
            1 for (text, _), out in zip(cases, rust_outputs) if out == text.encode("utf-8")
        )
        output_bytes_cases = sum(len(out) for out in rust_outputs)
        input_bytes_cases = sum(len(text.encode("utf-8")) for text, _ in cases)

        rust_bench, rust_wall = run_json(
            [str(binary), "bench", str(workload_path), str(args.passes)], env
        )
        bun_bench, bun_wall = run_json(
            [str(bun), str(TS_BENCH), "bench", str(workload_path), str(args.passes)],
            bun_env,
        )

    ops = rust_bench["ops"]
    if bun_bench["ops"] != ops:
        raise RuntimeError("op count mismatch")
    rust_median_ns = statistics.median(rust_bench["pass_ns"])
    bun_median_ns = statistics.median(bun_bench["pass_ns"])
    rust_alloc_per_op = rust_bench["alloc_count"] / ops
    rust_alloc_bytes_per_op = rust_bench["alloc_bytes"] / ops
    bun_malloc_per_op = bun_bench["malloc_count"] / ops
    bun_malloc_bytes_per_op = bun_bench["malloc_requested_bytes"] / ops
    returned_bytes_per_op = output_bytes_cases * REPEAT / ops

    report = {
        "schema": "claude-bench-kernel.benchmark.v1",
        "date_utc": datetime.now(UTC).isoformat(timespec="seconds"),
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "python": platform.python_version(),
            "rustc": tool_version(["rustc", "--version"]),
            "bun": tool_version([str(bun), "--version"]),
        },
        "source": {
            "upstream_revision": git_head(Path("/tmp/opencode/claude-code-bench")),
            "entry": "mods/diff/hooks/views/layout/truncate-start/truncate-start.ts",
            "entry_sha256": hashlib.sha256(ts_source.read_bytes()).hexdigest(),
            "graph_digest_sha256": json.loads((RESULTS / "graph.json").read_text())["digest_sha256"]
            if (RESULTS / "graph.json").is_file() else None,
            "generated_sha256": hashlib.sha256((RUST_DIR / "src" / "generated.rs").read_bytes()).hexdigest(),
        },
        "workload": {
            "seed": hex(SEED),
            "cases": len(cases),
            "repeat": REPEAT,
            "ops_per_pass": ops,
            "passes": args.passes,
            "workload_sha256": workload_sha,
            "input_bytes_per_case_sum": input_bytes_cases,
            "output_bytes_per_case_sum": output_bytes_cases,
            "returned_bytes_per_op": returned_bytes_per_op,
            "borrowed_cases": borrowed_cases,
            "owned_cases": len(cases) - borrowed_cases,
        },
        "correctness": {
            "oracle": "unmodified upstream TypeScript via Bun",
            "candidate": "generated native Rust",
            "exact_match": exact_match,
            "compared_outputs": len(cases),
            "dump_format": "CBKLOUT1: u32 count; repeated (u32 byte_len, UTF-8 bytes)",
            "rust_dump_sha256": rust_dump_sha,
            "bun_dump_sha256": bun_dump_sha,
        },
        "timing": {
            "bun": {
                "pass_ms": [round(ns / 1e6, 4) for ns in bun_bench["pass_ns"]],
                "median_ns_per_op": round(bun_median_ns / ops, 2),
                "min_ns_per_op": round(min(bun_bench["pass_ns"]) / ops, 2),
                "max_ns_per_op": round(max(bun_bench["pass_ns"]) / ops, 2),
                "median_ops_per_sec": round(ops / (bun_median_ns / 1e9)),
                "process_wall_s": round(bun_wall, 4),
            },
            "rust": {
                "pass_ms": [round(ns / 1e6, 4) for ns in rust_bench["pass_ns"]],
                "median_ns_per_op": round(rust_median_ns / ops, 2),
                "min_ns_per_op": round(min(rust_bench["pass_ns"]) / ops, 2),
                "max_ns_per_op": round(max(rust_bench["pass_ns"]) / ops, 2),
                "median_ops_per_sec": round(ops / (rust_median_ns / 1e9)),
                "process_wall_s": round(rust_wall, 4),
            },
            "median_speedup": round(bun_median_ns / rust_median_ns, 2),
            "scope": "in-process compute passes; process_wall_s includes startup, workload load, and allocation pass",
        },
        "allocations": {
            "rust": {
                "measurement": "exact global allocator wrapper, single full pass",
                "allocs_per_op": round(rust_alloc_per_op, 4),
                "allocated_bytes_per_op": round(rust_alloc_bytes_per_op, 2),
                "alloc_count_total": rust_bench["alloc_count"],
                "alloc_bytes_total": rust_bench["alloc_bytes"],
                "borrowed_ops": rust_bench["borrowed"],
                "owned_ops": rust_bench["owned"],
                "borrowed_ratio": round(rust_bench["borrowed"] / ops, 4),
            },
            "bun": {
                "measurement": "bun:jsc heapStats mimalloc counters, single full pass; process-level proxy including JSC internals",
                "malloc_count_per_op": round(bun_malloc_per_op, 4),
                "malloc_requested_bytes_per_op": round(bun_malloc_bytes_per_op, 2),
                "malloc_count_total": bun_bench["malloc_count"],
                "malloc_requested_bytes_total": bun_bench["malloc_requested_bytes"],
                "jsc_heap_growth_bytes": bun_bench["jsc_heap_growth_bytes"],
                "object_count_growth": bun_bench["object_count_growth"],
                "borrowed_ops": bun_bench["borrowed"],
                "owned_ops": bun_bench["owned"],
            },
            "reduction": {
                "allocation_calls_factor": round(bun_malloc_per_op / rust_alloc_per_op, 2)
                if rust_alloc_per_op else None,
                "allocated_bytes_factor": round(bun_malloc_bytes_per_op / rust_alloc_bytes_per_op, 2)
                if rust_alloc_bytes_per_op else None,
            },
        },
        "copies": {
            "result_identity": "fits return Cow::Borrowed(input) in Rust and the input string in TS; truncated outputs allocate a new string",
            "rust_allocated_bytes_proxy_per_op": round(rust_alloc_bytes_per_op, 2),
            "bun_malloc_requested_bytes_proxy_per_op": round(bun_malloc_bytes_per_op, 2),
            "returned_bytes_per_op": round(returned_bytes_per_op, 2),
            "rust_candidate_sha256": None,
        },
    }
    report["copies"]["rust_candidate_sha256"] = report["source"]["generated_sha256"]
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
    print(json.dumps({
        "exact_match": exact_match,
        "ops_per_pass": ops,
        "bun_median_ns_per_op": report["timing"]["bun"]["median_ns_per_op"],
        "rust_median_ns_per_op": report["timing"]["rust"]["median_ns_per_op"],
        "median_speedup": report["timing"]["median_speedup"],
        "rust_allocs_per_op": report["allocations"]["rust"]["allocs_per_op"],
        "bun_mallocs_per_op": report["allocations"]["bun"]["malloc_count_per_op"],
        "rust_alloc_bytes_per_op": report["allocations"]["rust"]["allocated_bytes_per_op"],
        "bun_malloc_bytes_per_op": report["allocations"]["bun"]["malloc_requested_bytes_per_op"],
    }, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
