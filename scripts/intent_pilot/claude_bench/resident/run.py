#!/usr/bin/env python3
"""Run the resident pure-function host experiment for truncateStart.

Compares fresh versus persistent isolated worker sessions on Node and Bun,
plus an in-process Rust Node-API addon (string, borrowed-buffer and shared-
buffer APIs). Writes evidence JSON under resident/evidence/.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import queue
import random
import re
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
from datetime import UTC, datetime
from pathlib import Path
from time import monotonic, perf_counter_ns

HERE = Path(__file__).resolve().parent
EVIDENCE = HERE / "evidence"
NATIVE_DIR = HERE / "native"
WORKER = HERE / "worker.mjs"
PARITY = HERE / "parity.mjs"
REFERENCE = HERE / "reference.mjs"
MICROBENCH = HERE / "microbench.mjs"
DEFAULT_UPSTREAM = Path("/tmp/opencode/claude-code-bench")
DEFAULT_BUN = Path("/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun")
DEFAULT_ESBUILD = Path("ozagia/web/node_modules/.bin/esbuild")
DEFAULT_ADDON_DIR = Path("/tmp/opencode/claude-bench-resident-addon")
DEFAULT_TARGET_DIR = Path("/tmp/opencode/claude-bench-resident-target")

TS_REL = "mods/diff/hooks/views/layout/truncate-start/truncate-start.ts"
MAGIC = b"CBKLWL01"
OUT_MAGIC = b"CBKLOUT1"
SEED_SAVED = 0x5C6
SEED_UNSEEN = 0x98133
CASE_COUNT = 512
SESSION_REPEAT = 32
KERNEL_SAVED_DUMP_SHA = "99cdcb303b5d461928380d76d8970a36050b974c2f6ff3dfef0637878b5fc132"
CLEAN_STATE = {
    "calls": 0,
    "sessions": 0,
    "marker": None,
    "scratch_nonzero": False,
    "native_scratch_nonzero": False,
    "held_output_nonzero": False,
}
_PSS_RE = re.compile(r"^Pss:\s+(\d+)\s+kB\s*$", re.MULTILINE)
_EOF = object()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def save_json(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=True) + "\n")


def round_ms(ns: int) -> float:
    return round(ns / 1e6, 6)


def median(values):
    if not values:
        return None
    value = statistics.median(values)
    return round(float(value), 6)


def command_text(command: list[str]) -> str:
    return " ".join(command)


def run_command(command: list[str], cwd: Path | None = None, timeout: float = 120.0):
    started = perf_counter_ns()
    proc = subprocess.run(
        command,
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    elapsed = round_ms(perf_counter_ns() - started)
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {command_text(command)}\n"
            f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    return proc, elapsed


def tool_version(command: list[str]) -> str | None:
    try:
        return subprocess.check_output(command, text=True, stderr=subprocess.DEVNULL).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def make_cases(seed: int) -> list[tuple[str, int]]:
    """Deterministic workload generator matching the kernel experiment."""
    rng = random.Random(seed)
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
        approx_width = max(1, len(text))
        if rng.random() < 0.25:
            cells = approx_width + rng.randint(0, 24)
        else:
            cells = rng.randint(1, max(2, min(approx_width - 1, 120)))
        cases.append((text, cells))
    return cases


def write_workload(path: Path, cases: list[tuple[str, int]], repeat: int) -> None:
    chunks = [MAGIC, struct.pack("<II", repeat, len(cases))]
    for text, cells in cases:
        raw = text.encode("utf-8")
        chunks.append(struct.pack("<II", cells, len(raw)))
        chunks.append(raw)
    path.write_bytes(b"".join(chunks))


def make_vectors(cases: list[tuple[str, int]]) -> dict:
    normal = [{"text": text, "cells": cells} for text, cells in cases]
    fixed_edges = [
        ("", 0), ("", 1), ("a", 0), ("a", 1), ("a", 2), ("…", 0),
        ("src/a.ts", 0), ("src/a.ts", 1), ("src/a.ts", 5), ("src/a.ts", 10),
        ("src/a.ts", 11), ("src/a.ts", 12), ("src/a.ts", 25),
        ("\ud800", 5), ("a\ud800b", 5), ("\udc00x", 5),
        ("\ud83d\ude00", 2), ("\ud83d\ude00", 3),
        ("\u0301" * 80 + "z.ts", 12), ("日😀Ａ\u0301\u200bx", 4),
    ]
    boundaries = [
        0x02FF, 0x0300, 0x036F, 0x0370, 0x200B, 0x200F, 0x2010,
        0x20D0, 0x20FF, 0x2100, 0x1100, 0x115F, 0x1160, 0x2E7F,
        0x2E80, 0x303E, 0x303F, 0x3041, 0x33FF, 0x3400, 0x4DBF,
        0x4DC0, 0x4E00, 0x9FFF, 0xA000, 0xA4CF, 0xAC00, 0xD7A3,
        0xF900, 0xFAFF, 0xFE00, 0xFE0F, 0xFE30, 0xFE4F, 0xFF00,
        0xFF60, 0xFFE0, 0xFFE6, 0x1F300, 0x1F64F, 0x1F650, 0x1F900,
        0x1F9FF, 0x1FA00, 0x20000, 0x3FFFD, 0x3FFFE, 0x10FFFF,
    ]
    for point in boundaries:
        char = chr(point)
        text = "dir/" + char + "/file.ts"
        fixed_edges.extend([(text, 1), (text, 3), (text, 8), (text, 20)])
    alphabet = list("ab/._-0123 \t日🚀\u0301\u200b\ufe0fＡé") + [
        "\ud800", "\udc00", "\ud83d\ude00",
    ]
    rng = random.Random(991)
    for _ in range(128):
        length = rng.randint(0, 48)
        text = "".join(rng.choice(alphabet) for _ in range(length))
        cells = rng.randint(0, 64)
        fixed_edges.append((text, cells))
    for text, cells in fixed_edges:
        normal.append({"text": text, "cells": cells})
    special = []
    for text in ["abc", "src/a.ts", "…", "", "日😀", "a\u0301b"]:
        for cells in ["NaN", "Infinity", "-Infinity", "-1", "-0.5", "0.5", "2.5", "4294967296"]:
            special.append({"text": text, "cells": cells})
    return {"normal": normal, "special": special}


def build_addon(target_dir: Path, addon_dir: Path, do_build: bool) -> dict:
    addon_dir.mkdir(parents=True, exist_ok=True)
    addon_path = addon_dir / "truncate_napi.node"
    build_ms = None
    if do_build:
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(target_dir)
        started = perf_counter_ns()
        proc = subprocess.run(
            [
                "cargo", "build", "--release", "--offline", "--locked",
                "--manifest-path", str(NATIVE_DIR / "Cargo.toml"),
            ],
            env=env, capture_output=True, text=True, check=False,
        )
        build_ms = round_ms(perf_counter_ns() - started)
        if proc.returncode != 0:
            raise RuntimeError(
                f"cargo build failed\nstdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
        built = target_dir / "release" / "libtruncate_napi.so"
        if not built.is_file():
            raise RuntimeError(f"missing native library {built}")
        shutil.copy2(built, addon_path)
    if not addon_path.is_file():
        raise RuntimeError(f"missing addon {addon_path}")
    return {
        "path": str(addon_path),
        "sha256": sha256_file(addon_path),
        "bytes": addon_path.stat().st_size,
        "build_ms": build_ms,
        "rustc": tool_version(["rustc", "--version"]),
        "cargo": tool_version(["cargo", "--version"]),
        "cargo_manifest_sha256": sha256_file(NATIVE_DIR / "Cargo.toml"),
        "source_sha256": sha256_file(NATIVE_DIR / "src" / "lib.rs"),
    }


def bundle_upstream(esbuild: Path, source: Path, out_path: Path) -> dict:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    started = perf_counter_ns()
    proc = subprocess.run(
        [
            str(esbuild), str(source), "--bundle", "--format=esm",
            "--platform=node", f"--outfile={out_path}",
        ],
        capture_output=True, text=True, check=False, timeout=120,
    )
    elapsed = round_ms(perf_counter_ns() - started)
    if proc.returncode != 0:
        raise RuntimeError(
            f"esbuild failed\nstdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
    return {
        "path": str(out_path),
        "sha256": sha256_file(out_path),
        "bytes": out_path.stat().st_size,
        "acquisition_ms": elapsed,
        "esbuild": tool_version([str(esbuild), "--version"]),
        "command": [
            str(esbuild), str(source), "--bundle", "--format=esm",
            "--platform=node", f"--outfile={out_path}",
        ],
    }


def _pss_kib(pid: int) -> int | None:
    try:
        text = Path(f"/proc/{pid}/smaps_rollup").read_text(encoding="ascii")
    except OSError:
        return None
    match = _PSS_RE.search(text)
    return int(match.group(1)) if match else None


class SessionLimit:
    def __init__(self, limit: int = 200):
        self.limit = limit
        self.count = 0

    def take(self) -> None:
        if self.count >= self.limit:
            raise RuntimeError(f"session limit exceeded ({self.limit})")
        self.count += 1


class WorkerSession:
    """One worker process with stdout/stderr readers and PSS sampling."""

    def __init__(self, command: list[str], limit: SessionLimit, cwd: Path | None = None):
        limit.take()
        self.command = command
        self.started_ns = perf_counter_ns()
        self.proc = subprocess.Popen(
            command,
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            start_new_session=(os.name == "posix"),
        )
        self.pid = self.proc.pid
        self.lines: queue.Queue = queue.Queue()
        self._eof = threading.Event()
        self._stop_sampler = threading.Event()
        self._pss_samples: list[int] = []
        self._stderr = bytearray()
        self._stdout_thread = threading.Thread(
            target=self._read_stdout, daemon=True, name=f"stdout-{self.pid}")
        self._stderr_thread = threading.Thread(
            target=self._read_stderr, daemon=True, name=f"stderr-{self.pid}")
        self._sampler_thread = threading.Thread(
            target=self._sample_pss, daemon=True, name=f"pss-{self.pid}")
        self._stdout_thread.start()
        self._stderr_thread.start()
        self._sampler_thread.start()

    def _read_stdout(self) -> None:
        buffer = bytearray()
        try:
            fd = self.proc.stdout.fileno()
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                buffer.extend(chunk)
                while True:
                    index = buffer.find(b"\n")
                    if index < 0:
                        break
                    line = bytes(buffer[:index + 1])
                    del buffer[:index + 1]
                    self.lines.put(line)
            if buffer:
                self.lines.put(bytes(buffer))
        finally:
            self._eof.set()
            self.lines.put(_EOF)

    def _read_stderr(self) -> None:
        try:
            fd = self.proc.stderr.fileno()
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                if len(self._stderr) < 65536:
                    self._stderr.extend(chunk[:65536 - len(self._stderr)])
        except OSError:
            pass

    def _sample_pss(self) -> None:
        while not self._stop_sampler.is_set():
            value = _pss_kib(self.pid)
            if value is not None:
                self._pss_samples.append(value)
            self._stop_sampler.wait(0.001)

    @property
    def stderr_text(self) -> str:
        return bytes(self._stderr)[:2000].decode("utf-8", "replace")

    @property
    def pss_samples(self) -> list[int]:
        return list(self._pss_samples)

    def send(self, command: dict) -> None:
        line = (json.dumps(command, separators=(",", ":")) + "\n").encode("utf-8")
        try:
            self.proc.stdin.write(line)
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError) as exc:
            raise RuntimeError(
                f"worker stdin write failed: {exc}; stderr={self.stderr_text!r}") from exc

    def readline(self, timeout: float = 30.0) -> bytes:
        deadline = monotonic() + timeout
        while True:
            remaining = deadline - monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"worker line timeout; pid={self.pid} rc={self.proc.poll()} "
                    f"stderr={self.stderr_text!r}")
            if self._eof.is_set() and self.lines.empty():
                raise EOFError(
                    f"worker closed stdout; pid={self.pid} rc={self.proc.poll()} "
                    f"stderr={self.stderr_text!r}")
            try:
                item = self.lines.get(timeout=min(remaining, 0.05))
            except queue.Empty:
                continue
            if item is _EOF:
                raise EOFError(
                    f"worker closed stdout; pid={self.pid} rc={self.proc.poll()} "
                    f"stderr={self.stderr_text!r}")
            return item

    def request(self, command: dict, timeout: float = 30.0) -> tuple[dict, int]:
        self.send(command)
        line = self.readline(timeout)
        reply = json.loads(line)
        return reply, perf_counter_ns()

    def close(self, timeout: float = 5.0) -> int:
        if self.proc.poll() is None:
            try:
                self.proc.stdin.write(b'{"op":"shutdown"}\n')
                self.proc.stdin.flush()
                self.proc.stdin.close()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                if os.name == "posix":
                    try:
                        os.killpg(self.proc.pid, signal.SIGKILL)
                    except OSError:
                        pass
                try:
                    self.proc.kill()
                except OSError:
                    pass
                try:
                    self.proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
        else:
            try:
                self.proc.stdin.close()
            except OSError:
                pass
        self._stop_sampler.set()
        for thread in (self._stdout_thread, self._stderr_thread, self._sampler_thread):
            thread.join(timeout=2.0)
        for stream in (self.proc.stdin, self.proc.stdout, self.proc.stderr):
            try:
                stream.close()
            except OSError:
                pass
        return self.proc.returncode


def worker_command(runtime: str, node: str, bun: str, impl: str, addon: str) -> list[str]:
    base = [node] if runtime == "node" else [bun]
    return base + [str(WORKER), "--impl", impl, "--addon", addon]


def summarize_pss(samples: list[int]) -> dict:
    if not samples:
        return {"samples": 0, "median_kib": None, "max_kib": None}
    return {
        "samples": len(samples),
        "median_kib": int(statistics.median(samples)),
        "max_kib": max(samples),
        "min_kib": min(samples),
    }


def fresh_session(command: list[str], workload_path: str, expected_digest: str,
                  limit: SessionLimit) -> dict:
    session = WorkerSession(command, limit)
    try:
        started = session.started_ns
        ready_line = session.readline(30.0)
        ready_ns = perf_counter_ns()
        ready = json.loads(ready_line)
        if ready.get("type") != "ready":
            raise RuntimeError(f"bad ready frame: {ready!r}")
        if not ready.get("addon_ok", True):
            raise RuntimeError(f"native addon unavailable: {ready.get('addon_error')}")
        if ready.get("state") != CLEAN_STATE:
            raise AssertionError(f"fresh ready state not clean: {ready.get('state')!r}")
        run_start = perf_counter_ns()
        reply, reply_ns = session.request(
            {"op": "run", "id": "fresh", "workload": workload_path}, 30.0)
        if reply.get("type") != "run":
            raise RuntimeError(f"run failed: {reply!r}")
        if reply.get("digest") != expected_digest:
            raise AssertionError(
                f"fresh digest mismatch: {reply.get('digest')} != {expected_digest}")
        if reply.get("state", {}).get("calls") != reply["counts"]["ops"]:
            raise AssertionError("fresh worker state did not record session ops")
        shutdown_start = perf_counter_ns()
        session.proc.stdin.write(b'{"op":"shutdown"}\n')
        session.proc.stdin.flush()
        session.proc.stdin.close()
        session.proc.wait(timeout=5.0)
        exit_ns = perf_counter_ns()
        returncode = session.proc.returncode
        if returncode != 0:
            raise RuntimeError(
                f"fresh worker exit {returncode}: {session.stderr_text!r}")
        return {
            "ready": ready,
            "reply": reply,
            "returncode": returncode,
            "timing": {
                "startup_ready_ms": round_ms(ready_ns - started),
                "run_roundtrip_ms": round_ms(reply_ns - run_start),
                "shutdown_exit_ms": round_ms(exit_ns - shutdown_start),
                "process_total_ms": round_ms(exit_ns - started),
                "worker_load_ms": reply["timing"]["load_ms"],
                "worker_run_ms": reply["timing"]["run_ms"],
                "worker_digest_ms": reply["timing"]["digest_ms"],
                "worker_total_ms": reply["timing"]["total_ms"],
                "worker_acquire_ms": ready["acquire"]["total_ms"],
            },
            "pss": summarize_pss(session.pss_samples),
            "memory": {
                "ready": ready.get("memory"),
                "after_run": reply.get("memory"),
                "worker_max_rss_kib": reply.get("max_rss_kib"),
            },
            "digest": reply["digest"],
        }
    finally:
        if session.proc.poll() is None:
            session.close()


def persistent_run(command: list[str], workloads: list[tuple[str, str, str]],
                   limit: SessionLimit) -> dict:
    session = WorkerSession(command, limit)
    try:
        started = session.started_ns
        ready_line = session.readline(30.0)
        ready_ns = perf_counter_ns()
        ready = json.loads(ready_line)
        if ready.get("type") != "ready":
            raise RuntimeError(f"bad ready frame: {ready!r}")
        if not ready.get("addon_ok", True):
            raise RuntimeError(f"native addon unavailable: {ready.get('addon_error')}")
        if ready.get("state") != CLEAN_STATE:
            raise AssertionError(f"persistent ready state not clean: {ready.get('state')!r}")
        time.sleep(0.02)
        idle_samples = [value for value in (_pss_kib(session.pid) for _ in range(5))
                        if value is not None]
        idle_pss = summarize_pss(idle_samples)

        cycles = []

        def cycle(slot: int, label: str) -> dict:
            name, path, expected = workloads[slot % len(workloads)]
            start = perf_counter_ns()
            reply, _reply_ns = session.request(
                {"op": "run", "id": label, "workload": path}, 30.0)
            if reply.get("type") != "run":
                raise RuntimeError(f"persistent run failed: {reply!r}")
            if reply.get("digest") != expected:
                raise AssertionError(
                    f"persistent digest mismatch {label}: "
                    f"{reply.get('digest')} != {expected}")
            run_reply_ns = perf_counter_ns()
            if reply.get("state", {}).get("calls") != reply["counts"]["ops"]:
                raise AssertionError("run state did not record session ops")
            reset_reply, reset_ns = session.request({"op": "reset"}, 30.0)
            if reset_reply.get("type") != "reset":
                raise RuntimeError(f"reset failed: {reset_reply!r}")
            reset_ns = perf_counter_ns()
            if reset_reply.get("state") != CLEAN_STATE:
                raise AssertionError(
                    f"reset state not clean: {reset_reply.get('state')!r}")
            if reply.get("impl") == "native-shared" and reply.get("tail_zero") is not True:
                raise AssertionError(f"native output buffer leak in {label}")
            return {
                "label": label,
                "workload": name,
                "reply": reply,
                "reset": reset_reply,
                "timing": {
                    "run_roundtrip_ms": round_ms(run_reply_ns - start),
                    "reset_roundtrip_ms": round_ms(reset_ns - run_reply_ns),
                    "cycle_ms": round_ms(reset_ns - start),
                    "worker_load_ms": reply["timing"]["load_ms"],
                    "worker_run_ms": reply["timing"]["run_ms"],
                    "worker_digest_ms": reply["timing"]["digest_ms"],
                    "worker_total_ms": reply["timing"]["total_ms"],
                    "worker_reset_ms": reset_reply.get("reset_ms"),
                    "state_before_reset_calls": reply.get("state", {}).get("calls"),
                    "state_after_reset_calls": reset_reply.get("state", {}).get("calls"),
                },
                "pss_after_reset": _pss_kib(session.pid),
            }

        cold = cycle(0, "cold")
        for index in range(5):
            cycles.append(cycle(index, f"warm-{index}"))

        # Isolation probe: observe state mutation, reset it, compare against
        # the fresh baseline state, and confirm run/reset state accumulation.
        state_before, _ = session.request({"op": "state"})
        if state_before.get("type") != "state" or state_before.get("state") != CLEAN_STATE:
            raise AssertionError(f"state before isolation probe not clean: {state_before!r}")
        mutated, _ = session.request({"op": "mutate", "marker": "isolation-sentinel"})
        mutated_state = mutated.get("state", {})
        mutated_visible = (
            mutated_state.get("marker") == "isolation-sentinel"
            and mutated_state.get("scratch_nonzero") is True
            and mutated_state.get("native_scratch_nonzero") is True
            and mutated_state.get("calls") == 7
        )
        observed, _ = session.request({"op": "state"})
        observed_visible = observed.get("state") == mutated_state
        reset, _ = session.request({"op": "reset"})
        reset_clean = reset.get("state") == CLEAN_STATE
        post_state, _ = session.request({"op": "state"})
        post_clean = post_state.get("state") == CLEAN_STATE
        probe_reply, _ = session.request(
            {"op": "run", "id": "post-reset-probe", "workload": workloads[0][1]}, 30.0)
        probe_ok = (
            probe_reply.get("type") == "run"
            and probe_reply.get("digest") == workloads[0][2]
            and probe_reply.get("state", {}).get("calls") == probe_reply["counts"]["ops"]
            and (probe_reply.get("impl") != "native-shared"
                 or probe_reply.get("tail_zero") is True)
        )
        final_reset, _ = session.request({"op": "reset"})
        final_clean = final_reset.get("state") == CLEAN_STATE
        isolation = {
            "fresh_baseline_state": CLEAN_STATE,
            "state_before_probe": state_before.get("state"),
            "mutated_state": mutated_state,
            "mutated_visible": bool(mutated_visible),
            "state_observed_after_mutate": bool(observed_visible),
            "cleared_by_reset": bool(reset_clean and post_clean and final_clean),
            "post_reset_state": post_state.get("state"),
            "post_reset_probe_digest": probe_reply.get("digest"),
            "post_reset_probe_ok": bool(probe_ok),
            "cold_state_before_reset_calls": cold["timing"]["state_before_reset_calls"],
            "cold_state_after_reset_calls": cold["timing"]["state_after_reset_calls"],
            "warm_tail_zero_all": all(
                item["reply"].get("impl") != "native-shared"
                or item["reply"].get("tail_zero") is True for item in [cold, *cycles]),
            "reset_state_clean_all": all(
                item["reset"].get("state") == CLEAN_STATE for item in [cold, *cycles]),
        }
        isolation_ok = (
            isolation["mutated_visible"]
            and isolation["state_observed_after_mutate"]
            and isolation["cleared_by_reset"]
            and isolation["post_reset_probe_ok"]
            and isolation["warm_tail_zero_all"]
            and isolation["reset_state_clean_all"]
        )
        exit_code = session.close()
        return {
            "ready": ready,
            "acquire": {
                "startup_ready_ms": round_ms(ready_ns - started),
                "worker_module_ms": ready["acquire"]["module_ms"],
                "worker_addon_ms": ready["acquire"]["addon_ms"],
                "worker_total_ms": ready["acquire"]["total_ms"],
            },
            "idle_pss": idle_pss,
            "cold": cold,
            "cycles": cycles,
            "isolation": isolation,
            "isolation_ok": bool(isolation_ok),
            "returncode": exit_code,
            "pss": summarize_pss(session.pss_samples),
            "memory": {
                "ready": ready.get("memory"),
                "cold_after_run": cold["reply"].get("memory"),
                "last_after_run": cycles[-1]["reply"].get("memory"),
                "last_reset": cycles[-1]["reset"].get("memory"),
                "worker_max_rss_kib": cycles[-1]["reply"].get("max_rss_kib"),
            },
        }
    finally:
        if session.proc.poll() is None:
            session.close()


def run_reference(runtime_cmd: list[str], source: str, workload: Path, out: Path) -> dict:
    proc, elapsed = run_command(
        [*runtime_cmd, str(REFERENCE), "--source", source,
         "--workload", str(workload), "--out", str(out)], timeout=120.0)
    lines = [line for line in proc.stdout.splitlines() if line.strip()]
    if not lines:
        raise RuntimeError("reference emitted no JSON")
    result = json.loads(lines[-1])
    result["process_ms"] = elapsed
    result["dump_sha256"] = sha256_file(out)
    result["dump_bytes"] = out.stat().st_size
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", type=Path, default=DEFAULT_UPSTREAM)
    parser.add_argument("--node", default="node")
    parser.add_argument("--bun", type=Path, default=DEFAULT_BUN)
    parser.add_argument("--esbuild", type=Path, default=DEFAULT_ESBUILD)
    parser.add_argument("--addon-dir", type=Path, default=DEFAULT_ADDON_DIR)
    parser.add_argument("--target-dir", type=Path, default=DEFAULT_TARGET_DIR)
    parser.add_argument("--evidence", type=Path, default=EVIDENCE)
    parser.add_argument("--skip-build", action="store_true")
    args = parser.parse_args()

    upstream = args.upstream.resolve()
    ts_source = upstream / TS_REL
    if not ts_source.is_file():
        parser.error(f"missing upstream source {ts_source}")
    bun = args.bun.resolve()
    esbuild = args.esbuild.resolve()
    node_found = shutil.which(args.node) or args.node
    node_path = str(Path(node_found).resolve())
    for path, label in [(Path(node_path), "node"), (bun, "bun"), (esbuild, "esbuild")]:
        if not path.is_file():
            parser.error(f"{label} not found: {path}")
    args.evidence.mkdir(parents=True, exist_ok=True)
    node_cmd = [node_path]
    bun_cmd = [str(bun)]

    print("[resident] building native addon", flush=True)
    addon = build_addon(args.target_dir, args.addon_dir, not args.skip_build)
    addon_path = addon["path"]

    with tempfile.TemporaryDirectory(
            prefix="claude-bench-resident-", dir="/tmp/opencode") as tmp:
        tmp_dir = Path(tmp)
        bundle_path = tmp_dir / "upstream-bundle.mjs"
        print("[resident] bundling upstream with esbuild", flush=True)
        bundle = bundle_upstream(esbuild, ts_source, bundle_path)

        saved_cases = make_cases(SEED_SAVED)
        unseen_cases = make_cases(SEED_UNSEEN)
        saved_path = tmp_dir / "saved.bin"
        unseen_path = tmp_dir / "unseen.bin"
        write_workload(saved_path, saved_cases, SESSION_REPEAT)
        write_workload(unseen_path, unseen_cases, SESSION_REPEAT)
        vectors_path = tmp_dir / "vectors.json"
        vectors = make_vectors(saved_cases + unseen_cases)
        save_json(vectors_path, vectors)

        print("[resident] running upstream references", flush=True)
        ref_bun_saved = run_reference(
            bun_cmd, str(ts_source), saved_path, tmp_dir / "ref-bun-saved.bin")
        ref_bun_unseen = run_reference(
            bun_cmd, str(ts_source), unseen_path, tmp_dir / "ref-bun-unseen.bin")
        ref_node_saved = run_reference(
            node_cmd, str(bundle_path), saved_path, tmp_dir / "ref-node-saved.bin")
        ref_node_unseen = run_reference(
            node_cmd, str(bundle_path), unseen_path, tmp_dir / "ref-node-unseen.bin")
        for a, b in [
            (ref_bun_saved, ref_node_saved),
            (ref_bun_unseen, ref_node_unseen),
        ]:
            if a["digest"] != b["digest"] or a["dump_sha256"] != b["dump_sha256"]:
                raise AssertionError(f"reference parity failure: {a} vs {b}")
        saved_digest = ref_bun_saved["digest"]
        unseen_digest = ref_bun_unseen["digest"]
        workloads = [
            ("saved", str(saved_path), saved_digest),
            ("unseen", str(unseen_path), unseen_digest),
        ]
        workload_info = {
            "saved": {
                "seed": SEED_SAVED,
                "cases": len(saved_cases),
                "session_repeat": SESSION_REPEAT,
                "file_sha256": sha256_file(saved_path),
                "file_bytes": saved_path.stat().st_size,
                "output_digest": saved_digest,
                "output_bytes": ref_bun_saved["output_bytes"],
                "borrowed_cases": ref_bun_saved["borrowed"],
                "owned_cases": ref_bun_saved["owned"],
                "matches_kernel_recorded_digest": saved_digest == KERNEL_SAVED_DUMP_SHA,
            },
            "unseen": {
                "seed": SEED_UNSEEN,
                "cases": len(unseen_cases),
                "session_repeat": SESSION_REPEAT,
                "file_sha256": sha256_file(unseen_path),
                "file_bytes": unseen_path.stat().st_size,
                "output_digest": unseen_digest,
                "output_bytes": ref_bun_unseen["output_bytes"],
                "borrowed_cases": ref_bun_unseen["borrowed"],
                "owned_cases": ref_bun_unseen["owned"],
            },
        }
        reference = {
            "bun_raw_ts_saved": ref_bun_saved,
            "node_esbuild_bundle_saved": ref_node_saved,
            "bun_raw_ts_unseen": ref_bun_unseen,
            "node_esbuild_bundle_unseen": ref_node_unseen,
            "saved_matches_kernel_recorded_digest":
                saved_digest == KERNEL_SAVED_DUMP_SHA,
        }
        save_json(args.evidence / "reference.json", reference)

        print("[resident] running differential parity (Node and Bun)", flush=True)
        parity_reports = {}
        for runtime, cmd, out_name in [
            ("node", node_cmd, "parity-node.json"),
            ("bun", bun_cmd, "parity-bun.json"),
        ]:
            out_path = args.evidence / out_name
            command = [
                *cmd, str(PARITY), "--bundle", str(bundle_path),
                "--addon", addon_path, "--vectors", str(vectors_path),
                "--out", str(out_path),
                "--workload", f"saved={saved_path}",
                "--workload", f"unseen={unseen_path}",
            ]
            _proc, elapsed = run_command(command, timeout=120.0)
            report = json.loads(out_path.read_text())
            report["process_ms"] = elapsed
            save_json(out_path, report)
            parity_reports[runtime] = report
            print(f"[resident] parity {runtime}: ok={report['parity_ok']} "
                  f"addon={report['addon_supported']}", flush=True)
            if not report["parity_ok"]:
                raise AssertionError(f"parity failed for {runtime}: {report['mismatches']}")

        print("[resident] running in-process microbenchmarks", flush=True)
        microbenches = {}
        for runtime, cmd, out_name in [
            ("node", [*node_cmd, "--expose-gc"], "microbench-node.json"),
            ("bun", bun_cmd, "microbench-bun.json"),
        ]:
            out_path = args.evidence / out_name
            command = [
                *cmd, str(MICROBENCH), "--workload", str(saved_path),
                "--addon", addon_path, "--passes", "5", "--repeat", "64",
                "--out", str(out_path),
            ]
            _proc, elapsed = run_command(command, timeout=180.0)
            report = json.loads(out_path.read_text())
            report["process_ms"] = elapsed
            save_json(out_path, report)
            microbenches[runtime] = report
            print(f"[resident] microbench {runtime}: "
                  f"{[(a['name'], a['ns_per_op']) for a in report['arms']]}", flush=True)

        configs = []
        for runtime, cmd in [("node", node_cmd), ("bun", bun_cmd)]:
            addon_supported = parity_reports[runtime]["addon_supported"]
            impls = ["js"] + (["native-string", "native-shared"] if addon_supported else [])
            for impl in impls:
                configs.append((runtime, cmd, impl, addon_supported))

        print("[resident] running fresh and persistent sessions", flush=True)
        limit = SessionLimit(240)
        session_results = []
        for runtime, cmd, impl, addon_supported in configs:
            command = worker_command(runtime, node_path, str(bun), impl, addon_path)
            name = f"{runtime}-{impl}"
            print(f"[resident] sessions {name}", flush=True)
            fresh = []
            for index in range(5):
                slot = index % len(workloads)
                workload_name, path, expected = workloads[slot]
                result = fresh_session(command, path, expected, limit)
                result["workload"] = workload_name
                fresh.append(result)
            persistent = persistent_run(command, workloads, limit)
            if persistent["returncode"] != 0:
                raise RuntimeError(f"persistent {name} exited {persistent['returncode']}")
            fresh_times = {
                "startup_ready_ms": median([
                    item["timing"]["startup_ready_ms"] for item in fresh]),
                "run_roundtrip_ms": median([
                    item["timing"]["run_roundtrip_ms"] for item in fresh]),
                "process_total_ms": median([
                    item["timing"]["process_total_ms"] for item in fresh]),
                "worker_total_ms": median([
                    item["timing"]["worker_total_ms"] for item in fresh]),
                "worker_run_ms": median([
                    item["timing"]["worker_run_ms"] for item in fresh]),
                "pss_max_kib": median([
                    item["pss"].get("max_kib") for item in fresh
                    if item["pss"].get("max_kib") is not None]),
            }
            persistent_times = {
                "cold_cycle_ms": persistent["cold"]["timing"]["cycle_ms"],
                "cold_run_roundtrip_ms":
                    persistent["cold"]["timing"]["run_roundtrip_ms"],
                "cycle_ms": median([
                    item["timing"]["cycle_ms"] for item in persistent["cycles"]]),
                "run_roundtrip_ms": median([
                    item["timing"]["run_roundtrip_ms"] for item in persistent["cycles"]]),
                "reset_roundtrip_ms": median([
                    item["timing"]["reset_roundtrip_ms"] for item in persistent["cycles"]]),
                "worker_total_ms": median([
                    item["timing"]["worker_total_ms"] for item in persistent["cycles"]]),
                "worker_run_ms": median([
                    item["timing"]["worker_run_ms"] for item in persistent["cycles"]]),
                "startup_ready_ms": persistent["acquire"]["startup_ready_ms"],
                "idle_pss_kib": persistent["idle_pss"].get("median_kib"),
                "peak_pss_kib": persistent["pss"].get("max_kib"),
                "pss_samples": persistent["pss"].get("samples"),
            }
            acquisition = {
                "fresh_process_total_ms": fresh_times["process_total_ms"],
                "fresh_startup_ready_ms": fresh_times["startup_ready_ms"],
                "fresh_worker_acquire_ms": median([
                    item["timing"]["worker_acquire_ms"] for item in fresh]),
                "fresh_worker_module_ms": median([
                    item["ready"]["acquire"]["module_ms"] for item in fresh]),
                "fresh_worker_addon_ms": median([
                    item["ready"]["acquire"]["addon_ms"] for item in fresh]),
                "persistent_startup_ready_ms": persistent["acquire"]["startup_ready_ms"],
                "persistent_module_ms": persistent["acquire"]["worker_module_ms"],
                "persistent_addon_ms": persistent["acquire"]["worker_addon_ms"],
                "persistent_amortized_over_5_sessions_ms":
                    round(persistent["acquire"]["startup_ready_ms"] / 5, 6),
            }
            config_result = {
                "name": name,
                "runtime": runtime,
                "impl": impl,
                "addon_supported": addon_supported,
                "fresh": fresh,
                "persistent": persistent,
                "medians": {"fresh": fresh_times, "persistent": persistent_times},
                "fresh_minus_persistent_cycle_ms": round(
                    fresh_times["process_total_ms"] - persistent_times["cycle_ms"], 6),
                "fresh_over_persistent_cycle": (
                    round(fresh_times["process_total_ms"] / persistent_times["cycle_ms"], 3)
                    if persistent_times["cycle_ms"] else None),
                "acquisition": acquisition,
                "isolation_ok": persistent["isolation_ok"],
                "all_digests_match": True,
                "all_tail_zero": all(
                    item["reply"].get("impl") != "native-shared"
                    or item["reply"].get("tail_zero") is True
                    for item in [persistent["cold"], *persistent["cycles"]]),
            }
            if not config_result["isolation_ok"]:
                raise AssertionError(
                    f"isolation failed for {name}: {persistent['isolation']}")
            session_results.append(config_result)

    environment = {
        "created_at": datetime.now(UTC).isoformat(),
        "platform": platform.platform(),
        "python": sys.version.split()[0],
        "node": tool_version([node_path, "--version"]),
        "bun_path": str(bun),
        "bun": tool_version([str(bun), "--version"]),
        "esbuild_path": str(esbuild),
        "esbuild": tool_version([str(esbuild), "--version"]),
        "rustc": tool_version(["rustc", "--version"]),
        "cargo": tool_version(["cargo", "--version"]),
        "cpu_count": os.cpu_count(),
        "upstream": str(upstream),
        "upstream_source": str(ts_source),
        "upstream_source_sha256": sha256_file(ts_source),
        "worker_script_sha256": sha256_file(WORKER),
        "owned_truncate_sha256": sha256_file(HERE / "truncate.mjs"),
        "workload_script_sha256": sha256_file(HERE / "workload.mjs"),
        "parity_script_sha256": sha256_file(PARITY),
        "microbench_script_sha256": sha256_file(MICROBENCH),
    }

    limits = [
        "The native addon contract covers valid UTF-8/Unicode scalar text and nonnegative integer uint32 cell budgets; lone UTF-16 surrogates and non-integer/negative/NaN/Infinity budgets are rejected by the native methods. The owned JS module matches the published JS semantics on those excluded domains.",
        "Node-API copies JS strings into UTF-16/UTF-8 on the string API and rebuilds a JS string for every result; string identity is not preserved there. The borrowed/shared APIs avoid input copies and avoid output copies for fitting results, but callers must retain and interpret the shared buffers.",
        "Browser, DOM, policy, hook loading, CLI startup, upstream test-suite execution and the real diff rendering are outside this experiment. Only the pure truncateStart helper and its three constant width tables are hosted.",
        "Fresh sessions include per-process runtime startup, module/addon acquisition and cold JIT; persistent steady sessions are warmed by the cold session and include explicit reset and pipe round trips. The reported medians do not isolate JIT warmup from process reuse.",
        "Bun's process.resourceUsage may be unavailable; session PSS is sampled from Linux /proc smaps_rollup approximately every 1 ms and short peaks may be missed. Worker heap/external counters are runtime-reported and approximate.",
        "Shared representation copy figures are byte-accounting models from the measured workload, not allocator traces. The native addon has no allocation counter.",
        "Node-API addon support was tested on this host's Node and Bun binaries only; other runtimes/architectures and wasm are not claimed.",
        "Evidence is a single-host run; raw samples are saved instead of making cross-host statistical claims.",
    ]

    report = {
        "schema": "ozma.claude_bench.resident.experiment/1",
        "environment": environment,
        "addon": addon,
        "upstream_bundle": bundle,
        "workloads": workload_info,
        "reference": reference,
        "parity": {
            runtime: {
                "path": f"evidence/parity-{runtime}.json",
                "parity_ok": report_data["parity_ok"],
                "addon_supported": report_data["addon_supported"],
                "addon_error": report_data["addon_error"],
                "counts": report_data["counts"],
                "mismatches": report_data["mismatches"],
                "workload_digests": report_data["workload_digests"],
            }
            for runtime, report_data in parity_reports.items()
        },
        "microbench": {
            runtime: {
                "path": f"evidence/microbench-{runtime}.json",
                "addon_supported": report_data["addon_supported"],
                "arms": report_data["arms"],
                "representation": report_data["representation"],
                "shape": report_data["shape"],
                "copy_model": report_data["copy_model"],
            }
            for runtime, report_data in microbenches.items()
        },
        "sessions": session_results,
        "artifact_files": sorted(
            path.name for path in args.evidence.glob("*.json")),
        "limits": limits,
    }
    save_json(args.evidence / "report.json", report)
    print(f"[resident] wrote {args.evidence / 'report.json'}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
