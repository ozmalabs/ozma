#!/usr/bin/env python3
"""Matched Node.js / Rust intent-pilot workload measurement.

Launches the real resident Node CLI worker (worker.js) and the standalone
rustc-compiled Rust CLI worker separately with identical line-JSON input.
Checks byte-for-byte stdout parity (including protocol errors), determinism
across repeats, and records steady-state Linux /proc/<pid>/smaps_rollup PSS
(KiB) plus wall times over multiple matched pairs.

No network, no service, no third-party Python packages.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import random
import re
import shutil
import statistics
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent
NODE_WORKER = ROOT / "worker.js"
REDUCER = ROOT / "reducer.js"
RUST_SRC = ROOT / "rust_worker.rs"
RUST_BIN = ROOT / "build" / "node_pilot_rust_worker"
RESULTS_DIR = ROOT / "results"
DEFAULT_OUTPUT = RESULTS_DIR / "measure.json"
DEFAULT_WORKLOAD = RESULTS_DIR / "workload.jsonl"

READY_LINE = b'{"ok":true,"type":"ready","protocol":1}\n'
SHUTDOWN_CMD = b'{"op":"shutdown"}\n'
BARRIER_CMD = b'{"op":"snapshot"}\n'
EXPECTED_ERROR_CODES = [
    "bad_json",
    "bad_request",
    "unknown_op",
    "empty_line",
    "bad_key",
    "bad_seq",
    "bad_value",
    "seq_mismatch",
    "key_exists",
    "key_missing",
]
PSS_RE = re.compile(r"^Pss:\s+(\d+)\s+kB\s*$", re.MULTILINE)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def compact_json(obj) -> str:
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=True)


def build_workload(seed: int, count: int) -> list[str]:
    """Deterministic synthetic stream: adds, updates, deletes, reads, snapshots, errors."""
    rng = random.Random(seed)
    keys = ["k%02d" % i for i in range(64)]
    present: set[str] = set()
    seq = 0
    lines: list[str] = []

    def emit(obj) -> None:
        lines.append(compact_json(obj))

    max_live_keys = 40

    def absent_key() -> str:
        absent = [k for k in keys if k not in present]
        if not absent:
            raise RuntimeError("workload generator exhausted key pool")
        return rng.choice(absent)

    def add_op() -> None:
        nonlocal seq
        if len(present) >= max_live_keys:
            # Keep the pool from saturating so later adds and missing-key
            # probes remain valid without letting the stream stall.
            if present:
                set_op()
            return
        key = absent_key()
        seq += 1
        present.add(key)
        emit({"op": "add", "key": key, "seq": seq, "value": rng.randint(-1000000, 1000000)})

    def set_op() -> None:
        nonlocal seq
        if not present:
            add_op()
            return
        key = rng.choice(sorted(present))
        seq += 1
        emit({"op": "set", "key": key, "seq": seq, "value": rng.randint(-1000000, 1000000)})

    def del_op() -> None:
        nonlocal seq
        if not present:
            add_op()
            return
        key = rng.choice(sorted(present))
        seq += 1
        present.remove(key)
        emit({"op": "del", "key": key, "seq": seq})

    error_cycle = [
        "dup_add", "missing_set", "seq", "bad_key", "bad_seq",
        "bad_value", "unknown", "bad_json", "bad_request", "empty",
    ]
    error_index = 0

    def error_op() -> None:
        nonlocal error_index
        kind = error_cycle[error_index % len(error_cycle)]
        error_index += 1
        if kind == "dup_add":
            key = rng.choice(sorted(present)) if present else "ghost"
            emit({"op": "add", "key": key, "seq": seq + 1, "value": 7})
        elif kind == "missing_set":
            key = absent_key()
            emit({"op": "set", "key": key, "seq": seq + 1, "value": 7})
        elif kind == "seq":
            key = rng.choice(sorted(present)) if present else "k00"
            stale = seq - 1 if seq > 0 else -4
            emit({"op": "set", "key": key, "seq": stale, "value": 7})
        elif kind == "bad_key":
            emit({"op": "get", "key": "bad key!"})
        elif kind == "bad_seq":
            emit({"op": "add", "key": "k63", "seq": "not-an-int", "value": 5})
        elif kind == "bad_value":
            emit({"op": "set", "key": "k00", "seq": seq + 1, "value": 1.5})
        elif kind == "unknown":
            emit({"op": "merge", "key": "k00"})
        elif kind == "bad_json":
            lines.append('{"op":"add","key":')
        elif kind == "bad_request":
            lines.append("[1,2,3]")
        else:
            lines.append("")

    while len(lines) < count:
        if len(lines) < 24:
            add_op()
            continue
        roll = rng.random()
        if roll < 0.06:
            error_op()
        elif roll < 0.50:
            if present and rng.random() < 0.88:
                set_op()
            elif len(present) < max_live_keys:
                add_op()
            else:
                set_op()
        elif roll < 0.72:
            if len(present) < max_live_keys and rng.random() < 0.8:
                add_op()
            else:
                set_op()
        elif roll < 0.84:
            if present and rng.random() < 0.9:
                del_op()
            elif len(present) < max_live_keys:
                add_op()
            else:
                del_op()
        elif roll < 0.96:
            if present and rng.random() < 0.75:
                key = rng.choice(sorted(present))
            else:
                key = rng.choice(["ghost_key", "missing_key", "k63"])
            emit({"op": "get", "key": key})
        else:
            emit({"op": "snapshot"})
    return lines


def lines_payload(lines: list[str]) -> bytes:
    return ("".join(line + "\n" for line in lines)).encode("utf-8")


def run_batch(cmd: list[str], payload: bytes, timeout: float = 90.0) -> dict:
    started = time.perf_counter()
    proc = subprocess.run(
        cmd,
        input=payload,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=str(ROOT),
        timeout=timeout,
    )
    elapsed_ms = (time.perf_counter() - started) * 1000.0
    return {
        "returncode": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
        "wall_ms": elapsed_ms,
    }


def count_errors(stdout: bytes) -> dict[str, int]:
    counts: dict[str, int] = {}
    for raw in stdout.splitlines():
        try:
            obj = json.loads(raw.decode("utf-8"))
        except Exception:
            counts["<unparseable>"] = counts.get("<unparseable>", 0) + 1
            continue
        if isinstance(obj, dict) and obj.get("type") == "error":
            code = str(obj.get("code"))
            counts[code] = counts.get(code, 0) + 1
    return counts


class WorkerSession:
    """Resident interactive worker with a draining stdout reader thread."""

    def __init__(self, cmd: list[str]):
        self.proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            cwd=str(ROOT),
        )
        self.cond = threading.Condition()
        self.lines: list[bytes] = []
        self.raw = bytearray()
        self.reader_error: str | None = None
        self.done = False
        self.thread = threading.Thread(target=self._reader, daemon=True)
        self.thread.start()

    def _reader(self) -> None:
        buffer = b""
        fd = self.proc.stdout.fileno()
        try:
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                self.raw.extend(chunk)
                buffer += chunk
                while b"\n" in buffer:
                    line, buffer = buffer.split(b"\n", 1)
                    with self.cond:
                        self.lines.append(line + b"\n")
                        self.cond.notify_all()
            if buffer:
                with self.cond:
                    self.lines.append(buffer)
                    self.cond.notify_all()
        except Exception as exc:  # pragma: no cover - diagnostic path
            self.reader_error = repr(exc)
        finally:
            with self.cond:
                self.done = True
                self.cond.notify_all()

    def send(self, data: bytes) -> None:
        view = memoryview(data)
        offset = 0
        while offset < len(view):
            written = self.proc.stdin.write(view[offset:])
            if not written:
                raise RuntimeError("stdin pipe closed while writing")
            offset += written

    def wait_for_lines(self, count: int, timeout: float) -> bool:
        deadline = time.monotonic() + timeout
        with self.cond:
            while len(self.lines) < count and not self.done:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    break
                self.cond.wait(remaining)
            return len(self.lines) >= count

    def finish(self, timeout: float) -> int:
        code = self.proc.wait(timeout=timeout)
        self.thread.join(timeout=10.0)
        with self.cond:
            done = self.done
        if not done:
            raise RuntimeError("stdout reader did not reach EOF")
        if self.reader_error is not None:
            raise RuntimeError("stdout reader failed: " + self.reader_error)
        return code

    def stderr_bytes(self) -> bytes:
        if self.proc.stderr is None:
            return b""
        return self.proc.stderr.read()

    def cleanup(self) -> None:
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait(timeout=10.0)
        self.thread.join(timeout=2.0)


def read_pss_kib(pid: int) -> int:
    path = "/proc/%d/smaps_rollup" % pid
    try:
        text = Path(path).read_text(encoding="ascii")
    except OSError as exc:
        raise RuntimeError("cannot read %s: %s" % (path, exc)) from exc
    match = PSS_RE.search(text)
    if match is None:
        raise RuntimeError("no Pss line in %s" % path)
    return int(match.group(1))


def measure_worker(
    name: str,
    cmd: list[str],
    lines: list[str],
    payload: bytes,
    samples: int,
    interval_s: float,
    ready_timeout: float = 30.0,
    workload_timeout: float = 120.0,
) -> dict:
    if not os.path.exists("/proc/self/smaps_rollup"):
        raise RuntimeError("this measurement requires Linux /proc/<pid>/smaps_rollup")
    session = WorkerSession(cmd)
    try:
        started = time.perf_counter()
        if not session.wait_for_lines(1, ready_timeout):
            raise RuntimeError("%s worker did not emit ready line" % name)
        ready_ms = (time.perf_counter() - started) * 1000.0
        with session.cond:
            first_line = session.lines[0]
        if first_line != READY_LINE:
            raise RuntimeError("%s worker emitted unexpected ready line: %r" % (name, first_line))

        work_started = time.perf_counter()
        session.send(payload)
        expected_replies = 1 + len(lines) + 1  # ready + workload lines + barrier snapshot
        if not session.wait_for_lines(expected_replies, workload_timeout):
            with session.cond:
                got = len(session.lines)
            raise RuntimeError(
                "%s worker produced %d/%d lines before timeout" % (name, got, expected_replies)
            )
        workload_ms = (time.perf_counter() - work_started) * 1000.0

        # Let the resident process settle after the barrier, then sample steady PSS.
        time.sleep(0.05)
        pss_samples = []
        for index in range(samples):
            pss_samples.append(read_pss_kib(session.proc.pid))
            if index + 1 < samples:
                time.sleep(interval_s)
        pss_median = float(statistics.median(pss_samples))

        shutdown_started = time.perf_counter()
        session.send(SHUTDOWN_CMD)
        returncode = session.finish(timeout=30.0)
        total_ms = (time.perf_counter() - started) * 1000.0
        shutdown_ms = (time.perf_counter() - shutdown_started) * 1000.0
        stderr = session.stderr_bytes()
        raw_stdout = bytes(session.raw)
        line_count = len(session.lines)
        return {
            "runtime": name,
            "returncode": returncode,
            "stderr_empty": len(stderr) == 0,
            "stderr_preview": stderr[:400].decode("utf-8", "replace"),
            "ready_ms": ready_ms,
            "workload_ms": workload_ms,
            "shutdown_ms": shutdown_ms,
            "total_ms": total_ms,
            "steady_pss_kib_samples": pss_samples,
            "steady_pss_kib_median": pss_median,
            "stdout_bytes": len(raw_stdout),
            "stdout_lines": line_count,
            "stdout_sha256": sha256_bytes(raw_stdout),
            "_raw_stdout": raw_stdout,
        }
    finally:
        session.cleanup()


def ensure_rust_binary(rebuild: bool) -> None:
    rustc = shutil.which("rustc")
    if rustc is None:
        raise RuntimeError("rustc not found on PATH; cannot build Rust worker")
    up_to_date = (
        RUST_BIN.exists()
        and not rebuild
        and RUST_BIN.stat().st_mtime >= RUST_SRC.stat().st_mtime
    )
    if up_to_date:
        return
    RUST_BIN.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [rustc, "-O", "--edition=2021", str(RUST_SRC), "-o", str(RUST_BIN)],
        check=True,
        cwd=str(ROOT),
    )


def tool_version(cmd: list[str]) -> str:
    try:
        out = subprocess.check_output(cmd, stderr=subprocess.STDOUT, text=True, timeout=15)
        return out.strip().splitlines()[0]
    except Exception as exc:
        return "unavailable: %s" % exc


def rounded(value: float, digits: int = 3) -> float:
    return round(float(value), digits)


def aggregate(pairs: list[dict], runtime: str) -> dict:
    values = [pair[runtime] for pair in pairs]
    pss = [v["steady_pss_kib_median"] for v in values]
    work = [v["workload_ms"] for v in values]
    ready = [v["ready_ms"] for v in values]
    total = [v["total_ms"] for v in values]
    return {
        "steady_pss_kib_median": rounded(statistics.median(pss)),
        "steady_pss_kib_min": rounded(min(pss)),
        "steady_pss_kib_max": rounded(max(pss)),
        "workload_ms_median": rounded(statistics.median(work)),
        "workload_ms_min": rounded(min(work)),
        "workload_ms_max": rounded(max(work)),
        "ready_ms_median": rounded(statistics.median(ready)),
        "ready_ms_min": rounded(min(ready)),
        "ready_ms_max": rounded(max(ready)),
        "total_ms_median": rounded(statistics.median(total)),
        "total_ms_min": rounded(min(total)),
        "total_ms_max": rounded(max(total)),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pairs", type=int, default=7, help="matched Node/Rust pairs (default 7)")
    parser.add_argument("--seed", type=int, default=20261223, help="workload RNG seed")
    parser.add_argument("--ops", type=int, default=2000, help="workload input lines before shutdown")
    parser.add_argument("--samples", type=int, default=5, help="PSS samples per worker run")
    parser.add_argument("--interval-ms", type=float, default=30.0, help="PSS sample interval")
    parser.add_argument("--rebuild-rust", action="store_true", help="force rustc rebuild")
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT, help="results JSON path")
    parser.add_argument("--workload-out", type=Path, default=DEFAULT_WORKLOAD, help="saved workload path")
    args = parser.parse_args()

    if args.pairs < 1:
        parser.error("--pairs must be >= 1")
    if args.samples < 1:
        parser.error("--samples must be >= 1")

    node = shutil.which("node")
    if node is None:
        raise RuntimeError("node not found on PATH")
    ensure_rust_binary(args.rebuild_rust)
    commands = {
        "node": [node, str(NODE_WORKER)],
        "rust": [str(RUST_BIN)],
    }

    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.workload_out.parent.mkdir(parents=True, exist_ok=True)

    lines = build_workload(args.seed, args.ops)
    workload_input = lines_payload(lines)
    parity_payload = lines_payload(lines + [compact_json({"op": "shutdown"})])
    measured_workload = workload_input + BARRIER_CMD
    measured_payload = measured_workload + SHUTDOWN_CMD
    args.workload_out.write_bytes(parity_payload)

    started_at = datetime.now(timezone.utc)

    # 1) Batch pipe parity, launched separately per process, with repeat check.
    batch: dict[str, dict] = {}
    for label, payload in (("parity", parity_payload), ("measured_baseline", measured_payload)):
        runs = {}
        for name in ("node", "rust"):
            run = run_batch(commands[name], payload)
            runs[name] = run
            if run["returncode"] != 0:
                raise RuntimeError(
                    "%s %s run failed rc=%d stderr=%r"
                    % (label, name, run["returncode"], run["stderr"][:300])
                )
            if run["stderr"]:
                raise RuntimeError("%s %s wrote stderr: %r" % (label, name, run["stderr"][:300]))
        if runs["node"]["stdout"] != runs["rust"]["stdout"]:
            node_lines = runs["node"]["stdout"].splitlines()
            rust_lines = runs["rust"]["stdout"].splitlines()
            first_diff = next(
                (i for i, (a, b) in enumerate(zip(node_lines, rust_lines)) if a != b),
                min(len(node_lines), len(rust_lines)),
            )
            raise RuntimeError(
                "%s stdout mismatch at line %d: node=%r rust=%r"
                % (
                    label,
                    first_diff + 1,
                    node_lines[first_diff] if first_diff < len(node_lines) else b"<eof>",
                    rust_lines[first_diff] if first_diff < len(rust_lines) else b"<eof>",
                )
            )
        batch[label] = runs

    # Repeat determinism: fresh processes for node and rust, same matched input.
    repeat = {}
    for name in ("node", "rust"):
        run = run_batch(commands[name], parity_payload)
        repeat[name] = run
        if run["returncode"] != 0 or run["stderr"]:
            raise RuntimeError("repeat %s run failed" % name)
        if run["stdout"] != batch["parity"][name]["stdout"]:
            raise RuntimeError("repeat %s stdout differs from first run" % name)

    parity_stdout = batch["parity"]["node"]["stdout"]
    parity_lines = parity_stdout.splitlines()
    error_counts = count_errors(parity_stdout)
    missing_codes = [code for code in EXPECTED_ERROR_CODES if error_counts.get(code, 0) < 1]
    if missing_codes:
        raise RuntimeError("workload missing expected error codes: %r" % missing_codes)
    expected_line_count = 1 + len(lines) + 1  # ready + workload + shutdown
    if len(parity_lines) != expected_line_count:
        raise RuntimeError(
            "parity line count %d != expected %d" % (len(parity_lines), expected_line_count)
        )
    if parity_lines[0] + b"\n" != READY_LINE:
        raise RuntimeError("first parity line is not the ready line")
    parsed_last = json.loads(parity_lines[-1].decode("utf-8"))
    if parsed_last.get("type") != "shutdown" or parsed_last.get("ok") is not True:
        raise RuntimeError("last parity line is not a shutdown reply")
    measured_baseline = batch["measured_baseline"]["node"]["stdout"]

    parity_record = {
        "passed": True,
        "node_equals_rust_bytes": True,
        "node_repeat_equals_first": True,
        "rust_repeat_equals_first": True,
        "input_sha256": sha256_bytes(parity_payload),
        "stdout_sha256": sha256_bytes(parity_stdout),
        "stdout_bytes": len(parity_stdout),
        "stdout_lines": len(parity_lines),
        "ready_first_line": True,
        "shutdown_last_line": True,
        "error_counts": {code: error_counts[code] for code in sorted(error_counts)},
        "expected_error_codes_present": EXPECTED_ERROR_CODES,
        "node_batch_wall_ms": rounded(batch["parity"]["node"]["wall_ms"]),
        "rust_batch_wall_ms": rounded(batch["parity"]["rust"]["wall_ms"]),
        "repeat_node_wall_ms": rounded(repeat["node"]["wall_ms"]),
        "repeat_rust_wall_ms": rounded(repeat["rust"]["wall_ms"]),
    }

    # 2) Matched resident pairs: startup ready, streamed workload, barrier,
    #    steady PSS samples, explicit shutdown.
    pairs = []
    for pair_index in range(args.pairs):
        order = ("node", "rust") if pair_index % 2 == 0 else ("rust", "node")
        pair: dict = {"pair": pair_index + 1, "order": list(order)}
        measured_raw: dict[str, bytes] = {}
        for name in order:
            result = measure_worker(
                name,
                commands[name],
                lines,
                measured_workload,
                args.samples,
                args.interval_ms / 1000.0,
            )
            measured_raw[name] = result.pop("_raw_stdout")
            result["launch_order"] = order.index(name) + 1
            pair[name] = result
        for name in ("node", "rust"):
            result = pair[name]
            if result["returncode"] != 0:
                raise RuntimeError("pair %d %s exit code %d" % (pair_index + 1, name, result["returncode"]))
            if not result["stderr_empty"]:
                raise RuntimeError("pair %d %s stderr: %r" % (pair_index + 1, name, result["stderr_preview"]))
            if result["stdout_lines"] != 1 + len(lines) + 2:
                raise RuntimeError("pair %d %s unexpected stdout line count" % (pair_index + 1, name))
            result["stdout_matches_measured_baseline"] = measured_raw[name] == measured_baseline
            if not result["stdout_matches_measured_baseline"]:
                raise RuntimeError("pair %d %s measured stdout differs from baseline" % (pair_index + 1, name))
            for key in ("ready_ms", "workload_ms", "shutdown_ms", "total_ms", "steady_pss_kib_median"):
                result[key] = rounded(result[key])
        if measured_raw["node"] != measured_raw["rust"]:
            raise RuntimeError("pair %d node/rust measured stdout mismatch" % (pair_index + 1))
        pair["stdout_parity"] = True
        pair["steady_pss_kib_delta_rust_minus_node"] = rounded(
            pair["rust"]["steady_pss_kib_median"] - pair["node"]["steady_pss_kib_median"]
        )
        pair["workload_ms_ratio_node_over_rust"] = rounded(
            pair["node"]["workload_ms"] / pair["rust"]["workload_ms"], 3
        )
        pairs.append(pair)

    node_summary = aggregate(pairs, "node")
    rust_summary = aggregate(pairs, "rust")
    summary = {
        "node": node_summary,
        "rust": rust_summary,
        "steady_pss_kib_ratio_node_over_rust": rounded(
            node_summary["steady_pss_kib_median"] / rust_summary["steady_pss_kib_median"]
        ),
        "steady_pss_kib_delta_node_minus_rust": rounded(
            node_summary["steady_pss_kib_median"] - rust_summary["steady_pss_kib_median"]
        ),
        "workload_ms_speedup_rust_over_node": rounded(
            node_summary["workload_ms_median"] / rust_summary["workload_ms_median"]
        ),
        "ready_ms_speedup_rust_over_node": rounded(
            node_summary["ready_ms_median"] / rust_summary["ready_ms_median"]
        ),
    }

    try:
        saved_workload_label = str(args.workload_out.resolve().relative_to(ROOT))
    except ValueError:
        saved_workload_label = str(args.workload_out)

    report = {
        "schema": "ozma.intent_pilot.node_pilot.measure.v1",
        "started_at_utc": started_at.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "finished_at_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "host": {
            "platform": platform.platform(),
            "system": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "python": platform.python_version(),
            "node": tool_version(["node", "--version"]),
            "rustc": tool_version(["rustc", "--version"]),
            "pss_source": "/proc/<pid>/smaps_rollup Pss line (KiB)",
        },
        "config": {
            "seed": args.seed,
            "workload_lines": len(lines),
            "pairs": args.pairs,
            "pss_samples_per_run": args.samples,
            "pss_interval_ms": args.interval_ms,
        },
        "commands": {
            "node": ["node", "worker.js"],
            "rust": [str(RUST_BIN.relative_to(ROOT))],
            "rust_build": [
                "rustc", "-O", "--edition=2021", "rust_worker.rs",
                "-o", "build/node_pilot_rust_worker",
            ],
        },
        "files": {
            "reducer": "reducer.js",
            "node_worker": "worker.js",
            "rust_source": "rust_worker.rs",
            "measure_script": "measure.py",
            "saved_workload": saved_workload_label,
        },
        "workload": {
            "seed": args.seed,
            "lines_before_shutdown": len(lines),
            "input_bytes": len(workload_input),
            "sha256": sha256_bytes(workload_input),
            "saved_input_with_shutdown_sha256": sha256_bytes(parity_payload),
            "response_types": ["ready", "result", "error", "shutdown"],
        },
        "parity": parity_record,
        "measurement_protocol": {
            "launch": "each worker launched separately as its own OS process with piped stdin/stdout/stderr",
            "ready_ms": "spawn to receipt of ready line",
            "workload_ms": "write workload bytes to stdin through receipt of trailing barrier snapshot reply (excludes PSS settle and shutdown)",
            "steady_pss_kib": "median of PSS samples after 50 ms settle following barrier, while resident and idle",
            "total_ms": "spawn through shutdown reply and process exit",
            "order": "launch order alternates node/rust each pair",
        },
        "summary": summary,
        "pairs": pairs,
    }

    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    print("Parity: OK (node == rust, repeats identical, %d lines, %d error codes)" % (
        len(parity_lines), len(error_counts)))
    print("Input:  %d lines (%d bytes), sha256=%s" % (
        len(lines), len(workload_input), sha256_bytes(workload_input)[:16]))
    print("%-6s %12s %12s %12s %12s" % ("run", "PSS KiB", "workload ms", "ready ms", "total ms"))
    for name, item in (("node", node_summary), ("rust", rust_summary)):
        print("%-6s %12.1f %12.3f %12.3f %12.3f" % (
            name, item["steady_pss_kib_median"], item["workload_ms_median"],
            item["ready_ms_median"], item["total_ms_median"]))
    print("PSS ratio node/rust: %.2fx (delta %.1f KiB); workload speedup rust/node: %.2fx" % (
        summary["steady_pss_kib_ratio_node_over_rust"],
        summary["steady_pss_kib_delta_node_minus_rust"],
        summary["workload_ms_speedup_rust_over_node"]))
    print("Recorded: %s" % args.output)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print("measure.py: ERROR: %s" % exc, file=sys.stderr)
        sys.exit(1)
