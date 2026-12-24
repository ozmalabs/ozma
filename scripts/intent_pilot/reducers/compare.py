#!/usr/bin/env python3
"""Compare owned-fixture reducer implementations with a common input.

Runs native Rust, direct wasm32 (Node host) and Node JS on input.txt, checks
byte-identical canonical output, and records repeatable hot-loop timings plus
one-shot process wall time. Only invokes toolchains already present locally;
never downloads anything. Missing optional runtimes are reported, not fetched.

Usage: python3 compare.py [--trials 7] [--iterations 20000] [--json results/timing.json]
"""
from __future__ import annotations

import argparse
import hashlib
import json
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
INPUT = HERE / "input.txt"
BUILD = HERE / "build"
NATIVE = BUILD / "reducer-native"
WASM = BUILD / "reducer.wasm"
BENCH_RE = re.compile(r"bench_ns=(\d+) iterations=(\d+)")


def sh(cmd: list[str], **kw) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, capture_output=True, text=True, **kw)


def impls() -> dict[str, dict]:
    found: dict[str, dict] = {}
    if NATIVE.exists():
        found["rust-native"] = {"cmd": [str(NATIVE), str(INPUT)], "bench": [str(NATIVE), str(INPUT), "--bench", "{n}"]}
    found["js-node"] = {"cmd": [shutil.which("node") or "node", str(HERE / "js_runner.js"), str(INPUT)],
                        "bench": [shutil.which("node") or "node", str(HERE / "js_runner.js"), str(INPUT), "--bench", "{n}"]}
    if WASM.exists():
        found["wasm-rust-node"] = {"cmd": [shutil.which("node") or "node", str(HERE / "wasm_runner.js"), str(WASM), str(INPUT)],
                                   "bench": [shutil.which("node") or "node", str(HERE / "wasm_runner.js"), str(WASM), str(INPUT), "--bench", "{n}"]}
    return found


def check_environment() -> dict:
    node = shutil.which("node")
    info: dict = {
        "platform": f"{platform.system()} {platform.release()} {platform.machine()}",
        "rustc": (sh(["rustc", "--version"]).stdout.strip() if shutil.which("rustc") else None),
        "node": (sh([node, "--version"]).stdout.strip() if node else None),
        "clang": (sh(["clang", "--version"]).stdout.splitlines()[0] if shutil.which("clang") else None),
        "wasm_ld": shutil.which("wasm-ld") or shutil.which("wasm-ld-18"),
        "javy": shutil.which("javy"),
        "wren": shutil.which("wren"),
        "node_webassembly": None,
        "wasm_imports": None,
        "wasm_size_bytes": WASM.stat().st_size if WASM.exists() else None,
    }
    if node:
        r = sh([node, "-e", "console.log(typeof WebAssembly === 'object' && !!new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0])))"])
        info["node_webassembly"] = r.returncode == 0 and r.stdout.strip() == "true"
    if WASM.exists() and node:
        r = sh([node, "-e", (
            "const fs=require('fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));"
            "console.log(JSON.stringify(WebAssembly.Module.imports(m)))"), str(WASM)])
        if r.returncode == 0:
            info["wasm_imports"] = json.loads(r.stdout)
    return info


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--trials", type=int, default=7)
    ap.add_argument("--iterations", type=int, default=20000)
    ap.add_argument("--json", type=Path)
    args = ap.parse_args()
    if min(args.iterations, args.trials) < 1:
        ap.error('trials and iterations must be positive')

    env = check_environment()
    available = impls()
    if not env['node']:
        print("node is required", file=sys.stderr)
        return 2
    if not NATIVE.exists() or not WASM.exists():
        print("run ./build.sh first; native/wasm results need build/ artifacts", file=sys.stderr)
        return 2
    if env['wasm_imports'] != []:
        raise RuntimeError('expected a self-contained Wasm module')

    outputs: dict[str, str] = {}
    hashes: dict[str, str] = {}
    for name, spec in available.items():
        r = sh(spec["cmd"])
        if r.returncode != 0:
            print(f"{name} failed: {r.stderr.strip()}", file=sys.stderr)
            return 1
        outputs[name] = r.stdout
        hashes[name] = hashlib.sha256(r.stdout.encode()).hexdigest()

    distinct = set(outputs.values())
    matches = len(distinct) == 1
    if not matches:
        for name in available:
            print(f"--- {name} ---\n{outputs[name]}")
        return 1

    timings: dict[str, dict] = {}
    for name, spec in available.items():
        bench_samples = []
        for _ in range(args.trials):
            cmd = [c.replace("{n}", str(args.iterations)) for c in spec["bench"]]
            r = sh(cmd)
            if r.returncode != 0 or r.stdout != outputs[name]:
                print(f"{name} bench failed: {r.stderr.strip()}", file=sys.stderr)
                return 1
            m = BENCH_RE.search(r.stderr)
            if not m or int(m.group(2)) != args.iterations:
                print(f"{name} missing bench output: {r.stderr!r}", file=sys.stderr)
                return 1
            bench_samples.append(int(m.group(1)) / args.iterations)
        wall = []
        for _ in range(15):
            t0 = time.perf_counter_ns()
            r = sh(spec["cmd"])
            wall.append((time.perf_counter_ns() - t0) / 1e6)
            if r.returncode != 0 or r.stdout != outputs[name]:
                return 1
        timings[name] = {
            "hot_ns_per_iter_median": statistics.median(bench_samples),
            "hot_ns_per_iter_min": min(bench_samples),
            "hot_ns_per_iter_max": max(bench_samples),
            "hot_trials": [round(x, 1) for x in bench_samples],
            "oneshot_process_ms_median": statistics.median(wall),
            "oneshot_process_ms_min": min(wall),
            "oneshot_process_ms_max": max(wall),
        }

    result = {
        "input": str(INPUT.relative_to(HERE)),
        "input_sha256": hashlib.sha256(INPUT.read_bytes()).hexdigest(),
        "output_sha256": hashes,
        "outputs_identical": matches,
        "environment": env,
        "iterations": args.iterations,
        "trials": args.trials,
        "timings": timings,
        "output": next(iter(outputs.values())) if matches else None,
    }
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(result, indent=2) + "\n")

    print(f"input sha256: {result['input_sha256']}")
    print(f"outputs identical: {matches}  ({', '.join(sorted(hashes.values()))})")
    print(f"environment: {env['platform']}; rustc={env['rustc']}; node={env['node']}; javy={env['javy'] or 'unavailable'}; clang={env['clang']}; wasm-ld={env['wasm_ld'] or 'unavailable'}")
    print(f"node WebAssembly: {env['node_webassembly']}; wasm imports: {env['wasm_imports']}; wasm size: {env['wasm_size_bytes']} bytes")
    print(f"hot timing per iteration (median of {args.trials} x {args.iterations} repetitions):")
    for name, t in timings.items():
        print(f"  {name:16s} {t['hot_ns_per_iter_median']:9.1f} ns/iter  range {t['hot_ns_per_iter_min']:.1f}..{t['hot_ns_per_iter_max']:.1f}  one-shot process median {t['oneshot_process_ms_median']:.2f} ms")
    return 0 if matches else 1


if __name__ == "__main__":
    raise SystemExit(main())
