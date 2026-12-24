#!/usr/bin/env python3
"""Linux /proc memory sampler for child processes (PSS/RSS samples + phases)."""

from __future__ import annotations

import json
import re
import statistics
import subprocess
import threading
import time


def _field(text: str, name: str):
    match = re.search(rf"^{re.escape(name)}:\s+(\d+)\s+kB$", text, re.M)
    return int(match.group(1)) if match else None


def read_proc_memory(pid: int):
    try:
        with open(f"/proc/{pid}/smaps_rollup", "r", encoding="utf-8") as stream:
            smaps = stream.read()
        with open(f"/proc/{pid}/status", "r", encoding="utf-8") as stream:
            status = stream.read()
    except (FileNotFoundError, ProcessLookupError, PermissionError):
        return None
    pss = _field(smaps, "Pss")
    rss = _field(smaps, "Rss")
    if pss is None or rss is None:
        return None
    return {
        "pss_kb": pss,
        "rss_kb": rss,
        "pss_anon_kb": _field(smaps, "Pss_Anon"),
        "pss_file_kb": _field(smaps, "Pss_File"),
        "rss_hwm_kb": _field(status, "VmHWM"),
        "rss_anon_kb": _field(status, "RssAnon"),
        "rss_file_kb": _field(status, "RssFile"),
    }


def run_sampled(command, *, env, cwd, poll_interval=0.003):
    """Run command and sample its /proc memory until exit.

    Worker stdout may contain JSON phase markers
    {"event":"phase","phase":"name"} to label subsequent samples.
    """
    started = time.monotonic()
    proc = subprocess.Popen(
        command,
        env=env,
        cwd=str(cwd),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
    )
    phase = "startup"
    lock = threading.Lock()
    stdout_lines = []
    stderr_chunks = []

    def read_stdout():
        nonlocal phase
        assert proc.stdout is not None
        for line in proc.stdout:
            stdout_lines.append(line)
            stripped = line.strip()
            if not stripped.startswith("{"):
                continue
            try:
                value = json.loads(stripped)
            except json.JSONDecodeError:
                continue
            if value.get("event") == "phase" and isinstance(value.get("phase"), str):
                with lock:
                    phase = value["phase"]

    def read_stderr():
        assert proc.stderr is not None
        stderr_chunks.append(proc.stderr.read())

    stdout_thread = threading.Thread(target=read_stdout, daemon=True)
    stderr_thread = threading.Thread(target=read_stderr, daemon=True)
    stdout_thread.start()
    stderr_thread.start()

    samples = []
    while proc.poll() is None:
        snapshot = read_proc_memory(proc.pid)
        if snapshot is not None:
            with lock:
                current_phase = phase
            snapshot["phase"] = current_phase
            snapshot["t_ms"] = round((time.monotonic() - started) * 1000, 2)
            samples.append(snapshot)
        time.sleep(poll_interval)
    returncode = proc.wait()
    stdout_thread.join(timeout=5)
    stderr_thread.join(timeout=5)
    duration_ms = (time.monotonic() - started) * 1000
    return {
        "returncode": returncode,
        "stdout": "".join(stdout_lines),
        "stderr": "".join(stderr_chunks),
        "samples": samples,
        "duration_ms": round(duration_ms, 2),
    }


def _stats(values):
    values = [value for value in values if value is not None]
    if not values:
        return None
    return {
        "min": min(values),
        "median": round(statistics.median(values), 2),
        "max": max(values),
        "count": len(values),
    }


def summarize_samples(samples):
    phases = {}
    for sample in samples:
        phases.setdefault(sample["phase"], []).append(sample)
    by_phase = {}
    for name, entries in phases.items():
        by_phase[name] = {
            "samples": len(entries),
            "pss_kb": _stats([entry["pss_kb"] for entry in entries]),
            "rss_kb": _stats([entry["rss_kb"] for entry in entries]),
            "pss_anon_kb_max": max(
                (entry["pss_anon_kb"] or 0) for entry in entries
            ),
            "pss_file_kb_max": max(
                (entry["pss_file_kb"] or 0) for entry in entries
            ),
            "rss_hwm_kb_max": max((entry["rss_hwm_kb"] or 0) for entry in entries),
        }
    peak_pss = max(samples, key=lambda entry: entry["pss_kb"]) if samples else None
    peak_rss = max(samples, key=lambda entry: entry["rss_kb"]) if samples else None
    return {
        "sample_count": len(samples),
        "by_phase": by_phase,
        "peak": {
            "pss_kb": peak_pss["pss_kb"] if peak_pss else None,
            "pss_phase": peak_pss["phase"] if peak_pss else None,
            "rss_kb": peak_rss["rss_kb"] if peak_rss else None,
            "rss_phase": peak_rss["phase"] if peak_rss else None,
            "rss_hwm_kb": (
                max((entry["rss_hwm_kb"] or 0) for entry in samples)
                if samples
                else None
            ),
        },
    }


def idle_median(samples, phase):
    entries = [sample for sample in samples if sample["phase"] == phase]
    if not entries:
        return None
    return {
        "samples": len(entries),
        "pss_kb": round(statistics.median(entry["pss_kb"] for entry in entries), 2),
        "rss_kb": round(statistics.median(entry["rss_kb"] for entry in entries), 2),
        "pss_min_kb": min(entry["pss_kb"] for entry in entries),
        "rss_min_kb": min(entry["rss_kb"] for entry in entries),
        "pss_max_kb": max(entry["pss_kb"] for entry in entries),
        "rss_max_kb": max(entry["rss_kb"] for entry in entries),
    }
