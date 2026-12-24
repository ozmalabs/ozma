#!/usr/bin/env python3
"""F8: checksum-verified read-only mmap addon, shared vs distinct resource files.

Builds the offline Rust Node-API addon, runs JS integration tests under Node 20
and Bun 1.5.0, then runs independent processes at concurrency 1, 4 and 8 in
two arms: (A) all map the same immutable file, (B) each maps an identical
distinct file. Samples /proc/<pid>/smaps and smaps_rollup for mapping PSS/RSS
and process anonymous/private PSS and RSS. Writes report.json with raw samples
and medians, and verifies checksum/drift rejection, read-only write denial,
private state isolation/mutation, and parent cleanup.
"""

from __future__ import annotations

import hashlib
import json
import os
import platform
import resource
import select
import shutil
import statistics
import subprocess
import tempfile
import time
from contextlib import suppress
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = Path("/tmp/opencode")
TARGET_DIR = ROOT / "claude-bench-shared-private-target"
BUILD_DIR = ROOT / "claude-bench-shared-private-build"
RESOURCE_SIZE = 16 * 1024 * 1024
MAGIC = b"OZMA-RESOURCE-V1\n"
RESOURCE_SEED = b"ozma-claude-bench-acquire-shared-private-resource-v1"
DEFAULT_BUN = ROOT / "ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun"
SCHEMA = "ozma.claude_bench.acquire.shared_private/1"
RUNTIMES = ("node", "bun")
CONCURRENCIES = (1, 4, 8)
ARMS = ("shared", "private")
METRICS = (
    "mapping_pss_kib",
    "mapping_rss_kib",
    "mapping_shared_clean_kib",
    "mapping_private_clean_kib",
    "mapping_anonymous_kib",
    "anonymous_pss_kib",
    "rollup_pss_kib",
    "rollup_rss_kib",
    "private_clean_kib",
    "private_dirty_kib",
)


def no_core() -> None:
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))


def run_cmd(
    command: list[str],
    *,
    env: dict | None = None,
    cwd: Path | None = None,
    timeout: int = 300,
) -> subprocess.CompletedProcess:
    return subprocess.run(
        command,
        env=env,
        cwd=cwd,
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
        preexec_fn=no_core,
    )


def build_addon() -> Path:
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(TARGET_DIR)
    proc = run_cmd(
        [
            "cargo",
            "build",
            "--release",
            "--offline",
            "--manifest-path",
            str(HERE / "Cargo.toml"),
        ],
        env=env,
        cwd=HERE,
        timeout=300,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"cargo build failed:\n{proc.stdout}\n{proc.stderr}")
    so = TARGET_DIR / "release" / "libshared_private_napi.so"
    if not so.is_file():
        raise RuntimeError(f"addon library missing: {so}")
    BUILD_DIR.mkdir(parents=True, exist_ok=True)
    addon = BUILD_DIR / "addon.node"
    shutil.copy2(so, addon)
    with open(addon, "rb") as handle:
        os.fsync(handle.fileno())
    return addon


def deterministic_resource_bytes() -> bytes:
    payload = hashlib.shake_256(RESOURCE_SEED).digest(RESOURCE_SIZE - len(MAGIC))
    return MAGIC + payload


def write_immutable(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    os.chmod(path, 0o444)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def parse_smaps(pid: int) -> dict:
    text = Path(f"/proc/{pid}/smaps").read_text()
    blocks: list[dict] = []
    current: dict | None = None
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        first = line.split()[0]
        if "-" in first and all(ch in "0123456789abcdef-" for ch in first):
            parts = line.split(None, 5)
            if len(parts) < 5:
                continue
            start_hex, end_hex = parts[0].split("-", 1)
            path = parts[5].strip() if len(parts) > 5 else ""
            current = {
                "start": int(start_hex, 16),
                "end": int(end_hex, 16),
                "perms": parts[1],
                "offset": parts[2],
                "dev": parts[3],
                "inode": int(parts[4]),
                "path": path,
                "fields": {},
            }
            blocks.append(current)
            continue
        if current is not None and ":" in line:
            key, _, value = line.partition(":")
            token = value.strip().split()[0] if value.strip() else ""
            if token.lstrip("-").isdigit():
                current["fields"][key.strip()] = int(token)
    return {"blocks": blocks}


def smaps_rollup(pid: int) -> dict:
    fields: dict[str, int] = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
        if ":" not in line:
            continue
        key, _, value = line.partition(":")
        token = value.strip().split()[0] if value.strip() else ""
        if token.lstrip("-").isdigit():
            fields[key.strip()] = int(token)
    return fields


def sample_process(pid: int, resource_path: Path) -> dict:
    parsed = parse_smaps(pid)
    target = str(resource_path)
    matching = [block for block in parsed["blocks"] if block["path"] == target]
    mapping = {
        "vmas": len(matching),
        "size_kib": sum(block["end"] - block["start"] for block in matching) // 1024,
        "rss_kib": sum(block["fields"].get("Rss", 0) for block in matching),
        "pss_kib": sum(block["fields"].get("Pss", 0) for block in matching),
        "pss_anon_kib": sum(block["fields"].get("Pss_Anon", 0) for block in matching),
        "pss_file_kib": sum(block["fields"].get("Pss_File", 0) for block in matching),
        "shared_clean_kib": sum(
            block["fields"].get("Shared_Clean", 0) for block in matching
        ),
        "shared_dirty_kib": sum(
            block["fields"].get("Shared_Dirty", 0) for block in matching
        ),
        "private_clean_kib": sum(
            block["fields"].get("Private_Clean", 0) for block in matching
        ),
        "private_dirty_kib": sum(
            block["fields"].get("Private_Dirty", 0) for block in matching
        ),
        "anonymous_kib": sum(block["fields"].get("Anonymous", 0) for block in matching),
        "referenced_kib": sum(block["fields"].get("Referenced", 0) for block in matching),
        "perms": sorted({block["perms"] for block in matching}),
        "inodes": sorted({block["inode"] for block in matching}),
    }
    rollup = smaps_rollup(pid)
    process = {
        "rss_kib": rollup.get("Rss", 0),
        "pss_kib": rollup.get("Pss", 0),
        "pss_anon_kib": rollup.get("Pss_Anon", 0),
        "pss_file_kib": rollup.get("Pss_File", 0),
        "pss_shmem_kib": rollup.get("Pss_Shmem", 0),
        "shared_clean_kib": rollup.get("Shared_Clean", 0),
        "shared_dirty_kib": rollup.get("Shared_Dirty", 0),
        "private_clean_kib": rollup.get("Private_Clean", 0),
        "private_dirty_kib": rollup.get("Private_Dirty", 0),
        "anonymous_kib": rollup.get("Anonymous", 0),
        "swap_kib": rollup.get("Swap", 0),
    }
    return {"mapping": mapping, "process": process}


def flat_metrics(sample: dict) -> dict:
    mapping = sample["mapping"]
    process = sample["process"]
    return {
        "mapping_pss_kib": mapping["pss_kib"],
        "mapping_rss_kib": mapping["rss_kib"],
        "mapping_shared_clean_kib": mapping["shared_clean_kib"],
        "mapping_private_clean_kib": mapping["private_clean_kib"],
        "mapping_anonymous_kib": mapping["anonymous_kib"],
        "anonymous_pss_kib": process["pss_anon_kib"],
        "rollup_pss_kib": process["pss_kib"],
        "rollup_rss_kib": process["rss_kib"],
        "private_clean_kib": process["private_clean_kib"],
        "private_dirty_kib": process["private_dirty_kib"],
    }


class WorkerProcess:
    def __init__(self, popen: subprocess.Popen, index: int, resource_path: Path):
        self.popen = popen
        self.index = index
        self.resource_path = resource_path
        self.pid = popen.pid

    def read_json(self, timeout: float = 30.0) -> dict:
        fd = self.popen.stdout.fileno()
        buffer = b""
        deadline = time.monotonic() + timeout
        while b"\n" not in buffer:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"worker {self.pid} response timed out")
            ready, _, _ = select.select([fd], [], [], remaining)
            if not ready:
                raise TimeoutError(f"worker {self.pid} response timed out")
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            buffer += chunk
        if not buffer:
            rc = self.popen.poll()
            stderr = b""
            if self.popen.stderr is not None:
                with suppress(OSError, ValueError):
                    stderr = self.popen.stderr.read()
            raise RuntimeError(
                f"worker {self.pid} exited without a response (rc={rc}): "
                f"{stderr.decode(errors='replace')[:1200]}"
            )
        line = buffer.split(b"\n", 1)[0]
        return json.loads(line.decode())

    def send(self, command: str) -> None:
        assert self.popen.stdin is not None
        self.popen.stdin.write(f"{command}\n".encode())
        self.popen.stdin.flush()

    def close_pipes(self) -> str:
        stderr_text = ""
        if self.popen.stdin is not None:
            with suppress(OSError, ValueError):
                self.popen.stdin.close()
        if self.popen.stderr is not None:
            with suppress(OSError, ValueError):
                stderr_text = (
                    self.popen.stderr.read().decode(errors="replace").strip()
                )
            with suppress(OSError, ValueError):
                self.popen.stderr.close()
        if self.popen.stdout is not None:
            with suppress(OSError, ValueError):
                self.popen.stdout.close()
        return stderr_text


def spawn_worker(
    runtime_path: str,
    addon: Path,
    resource_path: Path,
    expected: str,
    owner: str,
    index: int,
    cwd: Path,
) -> WorkerProcess:
    command = [
        runtime_path,
        str(HERE / "worker.mjs"),
        "--addon",
        str(addon),
        "--resource",
        str(resource_path),
        "--expected",
        expected,
        "--owner",
        owner,
        "--index",
        str(index),
    ]
    popen = subprocess.Popen(
        command,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=str(cwd),
        preexec_fn=no_core,  # noqa: PLW1509 - process is single-threaded
    )
    return WorkerProcess(popen, index, resource_path)


def terminate_workers(workers: list[WorkerProcess], grace: float = 5.0) -> None:
    for worker in workers:
        if worker.popen.poll() is None:
            with suppress(OSError):
                worker.popen.terminate()
    deadline = time.monotonic() + grace
    for worker in workers:
        if worker.popen.poll() is None:
            remaining = max(0.0, deadline - time.monotonic())
            try:
                worker.popen.wait(timeout=remaining)
            except subprocess.TimeoutExpired:
                with suppress(OSError):
                    worker.popen.kill()
                with suppress(subprocess.TimeoutExpired):
                    worker.popen.wait(timeout=2)
        worker.close_pipes()


def median_metrics(items: list[dict]) -> dict:
    return {
        key: round(float(statistics.median(item[key] for item in items)), 3)
        for key in METRICS
    }


def sum_metrics(items: list[dict]) -> dict:
    return {key: sum(item[key] for item in items) for key in METRICS}


def worker_expected_checks(ready: dict, index: int, owner: str) -> list[tuple[str, bool]]:
    marker = 100 + index
    return [
        ("verify_ok", ready.get("verify_ok") is True),
        ("magic_ok", ready.get("magic_ok") is True),
        ("view_matches_read", ready.get("view_matches_read") is True),
        ("isolation_ok", ready.get("isolation_ok") is True),
        (
            "fresh_session_zero",
            ready.get("fresh_session", {}).get("counter") == 0
            and ready.get("fresh_session", {}).get("mutations") == 0
            and ready.get("fresh_session", {}).get("owner") == f"{owner}-main",
        ),
        (
            "fresh_guard_zero",
            ready.get("fresh_guard", {}).get("counter") == 0
            and ready.get("fresh_guard", {}).get("mutations") == 0,
        ),
        (
            "mutated_session",
            ready.get("mutated", {}).get("counter") == 5
            and ready.get("mutated", {}).get("marker") == marker
            and ready.get("mutated", {}).get("mutations") == 3,
        ),
        (
            "guard_untouched_after_mutation",
            ready.get("guard_after_mutation", {}).get("counter") == 0
            and ready.get("guard_after_mutation", {}).get("mutations") == 0,
        ),
        (
            "reset_session_zero",
            ready.get("reset", {}).get("counter") == 0
            and ready.get("reset", {}).get("marker") == 0
            and ready.get("reset", {}).get("mutations") == 0,
        ),
        (
            "guard_kept_after_reset",
            ready.get("guard_after_reset", {}).get("counter") == 7
            and ready.get("guard_after_reset", {}).get("mutations") == 1,
        ),
        (
            "post_reset_bump",
            ready.get("after_reset_bump", {}).get("counter") == 5
            and ready.get("after_reset_bump", {}).get("mutations") == 1,
        ),
        (
            "js_private_state_mutated",
            ready.get("js_state", {}).get("counter") == 5
            and ready.get("js_state", {}).get("marker") == marker
            and ready.get("js_state", {}).get("history") == [3, 5]
            and ready.get("js_state", {}).get("owner") == owner,
        ),
    ]


def run_condition(
    runtime: str,
    runtime_path: str,
    addon: Path,
    concurrency: int,
    arm: str,
    shared_path: Path,
    private_paths: list[Path],
    expected: str,
    scratch: Path,
    expected_size: int,
) -> dict:
    if arm == "shared":
        paths = [shared_path] * concurrency
    else:
        paths = [private_paths[i] for i in range(concurrency)]
    workers: list[WorkerProcess] = []
    spawn_times: list[float] = []
    ready_times: list[float] = []
    recheck_times: list[float] = []
    exit_times: list[float] = []
    worker_reports: list[dict] = []
    try:
        for index in range(concurrency):
            owner = f"{runtime}-c{concurrency}-{arm}-w{index}"
            spawn_times.append(time.time())
            workers.append(
                spawn_worker(
                    runtime_path,
                    addon,
                    paths[index],
                    expected,
                    owner,
                    index,
                    scratch,
                )
            )
        ready_messages = []
        for worker in workers:
            message = worker.read_json(timeout=45.0)
            if message.get("type") != "ready":
                raise RuntimeError(f"worker {worker.pid} did not send ready: {message}")
            ready_times.append(time.time())
            ready_messages.append(message)
        # All N workers are now alive, mapped, verified and blocked on stdin.
        time.sleep(0.10)
        startup_samples = [sample_process(worker.pid, worker.resource_path) for worker in workers]

        for worker in workers:
            worker.send("recheck")
        recheck_messages = []
        for worker in workers:
            message = worker.read_json(timeout=45.0)
            if message.get("type") != "recheck":
                raise RuntimeError(f"worker {worker.pid} did not send recheck: {message}")
            recheck_times.append(time.time())
            recheck_messages.append(message)
        time.sleep(0.05)
        after_samples = [sample_process(worker.pid, worker.resource_path) for worker in workers]

        for worker in workers:
            worker.send("exit")
        exit_messages = []
        for worker in workers:
            message = worker.read_json(timeout=45.0)
            if message.get("type") != "exit":
                raise RuntimeError(f"worker {worker.pid} did not send exit: {message}")
            exit_messages.append(message)
        for worker in workers:
            worker.popen.wait(timeout=10.0)
            exit_times.append(time.time())
        for index, worker in enumerate(workers):
            stderr_text = worker.close_pipes()
            ready = ready_messages[index]
            recheck = recheck_messages[index]
            exit_msg = exit_messages[index]
            owner = ready["owner"]
            expected_checks = worker_expected_checks(ready, index, owner)
            recheck_ok = (
                recheck.get("verify_ok") is True
                and recheck.get("view_matches_read") is True
                and recheck.get("isolation_ok") is True
                and recheck.get("snapshot", {}).get("counter") == 6
                and recheck.get("snapshot", {}).get("marker") == 0
                and recheck.get("snapshot", {}).get("mutations") == 2
                and recheck.get("guard_snapshot", {}).get("counter") == 7
                and recheck.get("guard_snapshot", {}).get("mutations") == 1
                and recheck.get("js_state", {}).get("counter") == 6
                and recheck.get("js_state", {}).get("marker") == 100 + index
                and recheck.get("js_state", {}).get("history") == [3, 5, 6]
            )
            exit_ok = (
                exit_msg.get("closed") is True
                and exit_msg.get("resource_closed") is True
                and exit_msg.get("session_closed") is True
                and exit_msg.get("guard_closed") is True
                and exit_msg.get("js_state", {}).get("counter") == 6
            )
            samples = []
            for phase, sample in (("startup", startup_samples[index]), ("after_recheck", after_samples[index])):
                samples.append({"phase": phase, **sample})
            flat_by_phase = [flat_metrics(sample) for sample in samples]
            worker_summary = median_metrics(flat_by_phase)
            worker_info = ready["info"]
            actual_stat = os.stat(worker.resource_path)
            worker_checks = [
                ("ready_mutation_checks", all(ok for _, ok in expected_checks)),
                ("recheck_ok", recheck_ok),
                ("exit_close_ok", exit_ok),
                ("worker_exit_zero", worker.popen.returncode == 0),
                ("info_size", worker_info.get("size") == expected_size),
                ("info_checksum", worker_info.get("checksum") == expected),
                ("info_mode_0444", worker_info.get("mode") == "444"),
                ("info_readonly", worker_info.get("readOnly") is True and worker_info.get("mapped") is True),
                ("info_inode_matches_stat", worker_info.get("inode") == actual_stat.st_ino),
                (
                    "mapping_single_vma_r_only_shared",
                    all(
                        sample["mapping"]["vmas"] >= 1
                        and sample["mapping"]["perms"] == ["r--s"]
                        and sample["mapping"]["size_kib"] == expected_size // 1024
                        and sample["mapping"]["inodes"] == [actual_stat.st_ino]
                        for sample in samples
                    ),
                ),
                (
                    "mapping_resident_rss",
                    all(
                        sample["mapping"]["rss_kib"] >= int(expected_size // 1024 * 0.9)
                        for sample in samples
                    ),
                ),
                (
                    "process_anonymous_private_pss",
                    all(
                        sample["process"]["pss_anon_kib"] > 0
                        and sample["process"]["pss_kib"] >= sample["process"]["pss_anon_kib"]
                        and sample["process"]["rss_kib"] > sample["mapping"]["rss_kib"]
                        for sample in samples
                    ),
                ),
            ]
            worker_reports.append(
                {
                    "index": index,
                    "pid": worker.pid,
                    "owner": owner,
                    "resource_path": str(worker.resource_path),
                    "spawn_at": spawn_times[index],
                    "ready_at": ready_times[index],
                    "recheck_at": recheck_times[index],
                    "exit_at": exit_times[index],
                    "returncode": worker.popen.returncode,
                    "stderr": stderr_text[:500],
                    "ready": ready,
                    "recheck": recheck,
                    "exit": exit_msg,
                    "samples": samples,
                    "summary": worker_summary,
                    "checks": [{"name": name, "ok": bool(ok)} for name, ok in worker_checks],
                    "checks_ok": all(ok for _, ok in worker_checks),
                }
            )
    except Exception:
        terminate_workers(workers)
        raise

    shared_inode = os.stat(shared_path).st_ino
    inodes = [worker["ready"]["info"]["inode"] for worker in worker_reports]
    pids = [worker["pid"] for worker in worker_reports]
    overlap_start = max(ready_times)
    overlap_end = min(exit_times)
    worker_summaries = [worker["summary"] for worker in worker_reports]
    condition_checks = [
        ("all_workers_ok", all(worker["checks_ok"] for worker in worker_reports)),
        ("processes_unique_pids", len(set(pids)) == concurrency),
        (
            "processes_held_concurrently",
            overlap_end > overlap_start and all(exit_times[i] > ready_times[i] for i in range(concurrency)),
        ),
        (
            "all_inodes_shared_arm"
            if arm == "shared"
            else "all_inodes_distinct_private_arm",
            (len(set(inodes)) == 1 and inodes[0] == shared_inode)
            if arm == "shared"
            else (len(set(inodes)) == concurrency and shared_inode not in set(inodes)),
        ),
        (
            "mapping_pss_shared_one_copy"
            if arm == "shared"
            else "mapping_pss_private_n_copies",
            True,
        ),
    ]
    medians = median_metrics(worker_summaries)
    sums = sum_metrics(worker_summaries)
    if arm == "shared":
        target = expected_size // 1024
        pss_ok = 0.85 * target <= sums["mapping_pss_kib"] <= 1.15 * target
    else:
        target = concurrency * (expected_size // 1024)
        pss_ok = 0.85 * target <= sums["mapping_pss_kib"] <= 1.15 * target
    condition_checks[-1] = (condition_checks[-1][0], pss_ok)
    checks_ok = all(ok for _, ok in condition_checks)
    return {
        "runtime": runtime,
        "concurrency": concurrency,
        "arm": arm,
        "resource_paths": [str(path) for path in paths],
        "inodes": inodes,
        "shared_inode": shared_inode,
        "pids": pids,
        "held_overlap_seconds": round(max(0.0, overlap_end - overlap_start), 4),
        "workers": worker_reports,
        "medians": medians,
        "sums": sums,
        "min": {key: min(item[key] for item in worker_summaries) for key in METRICS},
        "max": {key: max(item[key] for item in worker_summaries) for key in METRICS},
        "checks": [{"name": name, "ok": bool(ok)} for name, ok in condition_checks],
        "checks_ok": checks_ok,
    }


def run_integration(
    runtime: str,
    runtime_path: str,
    addon: Path,
    resource: Path,
    expected: str,
    out_path: Path,
) -> dict:
    command = [
        runtime_path,
        str(HERE / "tests" / "integration.mjs"),
        "--addon",
        str(addon),
        "--resource",
        str(resource),
        "--expected",
        expected,
        "--output",
        str(out_path),
    ]
    proc = run_cmd(command, cwd=HERE, timeout=240)
    if out_path.is_file():
        result = json.loads(out_path.read_text())
    else:
        result = {"ok": False, "error": "integration output missing"}
    result["returncode"] = proc.returncode
    result["stdout"] = proc.stdout[:2000]
    result["stderr"] = proc.stderr[:2000]
    result["ok"] = bool(result.get("ok")) and proc.returncode == 0
    return result


def integration_controls(integrations: dict) -> dict:
    names = [
        "wrong_expected_digest",
        "short_expected_digest",
        "nonhex_digest",
        "missing_resource",
        "corrupt_content_rejected",
        "truncated_resource_rejected",
        "bad_magic_rejected",
        "writable_resource_rejected",
        "runtime_drift_rejected",
        "immutable_file_open_write_denied",
        "readonly_map_write_denied_sigsegv",
        "borrow_over_max",
        "read_over_max",
        "borrow_out_of_bounds",
        "offset_past_end",
        "negative_offset",
        "fractional_offset",
        "nan_offset",
        "unsafe_offset",
        "session_other_isolated",
        "session_reset_leaves_other",
        "session_second_stays_isolated",
        "session_wrong_type",
        "resource_wrong_type",
    ]
    result = {}
    for runtime in RUNTIMES:
        checks = {
            item["name"]: item
            for item in integrations[runtime].get("checks_detail", [])
        }
        rejected = {}
        for name in names:
            key = (
                f"{name}_rejected"
                if f"{name}_rejected" in checks
                else name
            )
            item = checks.get(key) or checks.get(name)
            rejected[key] = bool(item and item.get("ok"))
        diagnostics = {}
        for name in (
            "truncated_diagnostic",
            "writable_diagnostic",
            "drift_diagnostic",
            "readonly_map_write_denied_sigsegv",
        ):
            if name in checks:
                diagnostics[name] = checks[name].get("detail") or checks[name].get("ok")
        result[runtime] = {
            "integration_ok": integrations[runtime].get("ok") is True,
            "checks": integrations[runtime].get("checks"),
            "rejected": rejected,
            "all_rejected": all(rejected.values()),
            "diagnostics": diagnostics,
        }
    return result


def run_abort_probe(
    runtime_path: str,
    addon: Path,
    resource_path: Path,
    expected: str,
    scratch: Path,
) -> dict:
    worker = spawn_worker(
        runtime_path,
        addon,
        resource_path,
        expected,
        "cleanup-abort-probe",
        0,
        scratch,
    )
    try:
        ready = worker.read_json(timeout=30.0)
        pid = worker.pid
        worker.popen.terminate()
        try:
            worker.popen.wait(timeout=10.0)
        except subprocess.TimeoutExpired:
            worker.popen.kill()
            worker.popen.wait(timeout=10.0)
        time.sleep(0.05)
        proc_gone = not Path(f"/proc/{pid}").exists()
        stderr = worker.close_pipes()
        return {
            "spawned_pid": pid,
            "ready": ready.get("type") == "ready",
            "returncode": worker.popen.returncode,
            "terminated_by_parent": worker.popen.returncode != 0,
            "proc_entry_gone": proc_gone,
            "stderr": stderr[:300],
            "ok": ready.get("type") == "ready" and proc_gone,
        }
    finally:
        if worker.popen.poll() is None:
            worker.popen.kill()
            worker.popen.wait(timeout=5)
        worker.close_pipes()


def lingering_worker_pids() -> list[int]:
    needle = str(HERE / "worker.mjs").encode()
    found = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            cmdline = (entry / "cmdline").read_bytes()
        except OSError:
            continue
        if needle in cmdline:
            found.append(int(entry.name))
    return sorted(found)


def main() -> int:
    node_path = shutil.which("node") or "node"
    bun_path = str(DEFAULT_BUN)
    for name, path in (("node", node_path), ("bun", bun_path)):
        if name == "bun" and not Path(path).is_file():
            raise SystemExit(f"bun binary missing: {path}")
    node_version = run_cmd([node_path, "--version"], timeout=30).stdout.strip()
    bun_version = run_cmd([bun_path, "--version"], timeout=30).stdout.strip()
    rustc_version = run_cmd(["rustc", "--version"], timeout=30).stdout.strip()
    cargo_version = run_cmd(["cargo", "--version"], timeout=30).stdout.strip()

    addon = build_addon()
    resource_bytes = deterministic_resource_bytes()
    assert len(resource_bytes) == RESOURCE_SIZE
    expected = hashlib.sha256(resource_bytes).hexdigest()
    assert resource_bytes.startswith(MAGIC)

    scratch = Path(tempfile.mkdtemp(prefix="ozma-shared-private-", dir=ROOT))
    all_workers: list[WorkerProcess] = []
    report: dict = {
        "schema": SCHEMA,
        "created_at": datetime.now(UTC).isoformat(),
        "environment": {
            "node": {"path": node_path, "version": node_version},
            "bun": {"path": bun_path, "version": bun_version},
            "rustc": rustc_version,
            "cargo": cargo_version,
            "kernel": platform.release(),
            "machine": platform.machine(),
            "python": platform.python_version(),
            "page_size_bytes": os.sysconf("SC_PAGE_SIZE"),
        },
        "resource": {
            "path": None,
            "size_bytes": RESOURCE_SIZE,
            "size_mib": RESOURCE_SIZE / (1024 * 1024),
            "magic": MAGIC.decode("utf-8"),
            "seed": RESOURCE_SEED.decode("utf-8"),
            "generator": "hashlib.shake_256(seed).digest(size-len(magic)) prefixed by magic",
            "sha256": expected,
            "mode": "0444",
            "deterministic": True,
        },
        "method": {
            "arms": {
                "shared": "all processes map the same immutable file (same inode)",
                "private": "each process maps its own byte-identical immutable copy (distinct inodes)",
            },
            "concurrency": list(CONCURRENCIES),
            "runtimes": list(RUNTIMES),
            "addon": "offline Rust Node-API cdylib with raw N-API declarations; mmap(PROT_READ, MAP_SHARED)",
            "mapping_metrics": "sum over /proc/<pid>/smaps VMAs whose path matches the resource",
            "process_metrics": "/proc/<pid>/smaps_rollup: Pss_Anon is anonymous/private PSS, Rss is process RSS",
            "sampling": [
                "startup (all workers ready and blocked on parent gate)",
                "after_recheck (each worker re-verifies checksum and mutates private state)",
            ],
            "cleanup": "children reaped, forced terminate probe, resource hashes unchanged, scratch removed",
        },
    }
    try:
        shared_dir = scratch / "shared"
        private_dir = scratch / "private"
        shared_path = shared_dir / "resource.bin"
        write_immutable(shared_path, resource_bytes)
        private_paths: list[Path] = []
        for index in range(max(CONCURRENCIES)):
            path = private_dir / f"copy-{index:02d}" / "resource.bin"
            write_immutable(path, resource_bytes)
            private_paths.append(path)
        all_inodes = {
            "shared": shared_path.stat().st_ino,
            "private": [path.stat().st_ino for path in private_paths],
        }
        report["resource"]["path"] = str(shared_path)
        report["resource"]["shared_inode"] = all_inodes["shared"]
        report["resource"]["private_inodes"] = all_inodes["private"]
        report["resource"]["private_inodes_distinct"] = (
            len(set(all_inodes["private"])) == len(all_inodes["private"])
            and all_inodes["shared"] not in set(all_inodes["private"])
        )
        report["resource"]["sha256_shared"] = sha256_file(shared_path)
        report["resource"]["sha256_private"] = [sha256_file(path) for path in private_paths]

        integration_dir = scratch / "integration"
        integration_dir.mkdir(parents=True, exist_ok=True)
        runtimes = {"node": node_path, "bun": bun_path}
        integrations = {}
        for runtime in RUNTIMES:
            out_path = integration_dir / f"integration-{runtime}.json"
            integrations[runtime] = run_integration(
                runtime,
                runtimes[runtime],
                addon,
                shared_path,
                expected,
                out_path,
            )
        report["integration"] = {
            runtime: {
                "ok": integrations[runtime]["ok"],
                "checks": integrations[runtime].get("checks"),
                "runtime_name": integrations[runtime].get("runtime"),
                "error": integrations[runtime].get("error"),
                "returncode": integrations[runtime].get("returncode"),
                "stderr": integrations[runtime].get("stderr"),
                "checks_detail": integrations[runtime].get("checks_detail", []),
            }
            for runtime in RUNTIMES
        }
        report["negative_controls"] = integration_controls(integrations)

        conditions = []
        for runtime in RUNTIMES:
            for concurrency in CONCURRENCIES:
                for arm in ARMS:
                    condition = run_condition(
                        runtime,
                        runtimes[runtime],
                        addon,
                        concurrency,
                        arm,
                        shared_path,
                        private_paths,
                        expected,
                        scratch,
                        RESOURCE_SIZE,
                    )
                    conditions.append(condition)
        report["conditions"] = conditions

        sharing = {}
        for runtime in RUNTIMES:
            sharing[runtime] = {}
            for concurrency in CONCURRENCIES:
                shared_condition = next(
                    item
                    for item in conditions
                    if item["runtime"] == runtime
                    and item["concurrency"] == concurrency
                    and item["arm"] == "shared"
                )
                private_condition = next(
                    item
                    for item in conditions
                    if item["runtime"] == runtime
                    and item["concurrency"] == concurrency
                    and item["arm"] == "private"
                )
                shared_pss = shared_condition["sums"]["mapping_pss_kib"]
                private_pss = private_condition["sums"]["mapping_pss_kib"]
                sharing[runtime][str(concurrency)] = {
                    "shared_sum_mapping_pss_kib": shared_pss,
                    "private_sum_mapping_pss_kib": private_pss,
                    "ratio_private_over_shared": round(private_pss / shared_pss, 4)
                    if shared_pss
                    else None,
                    "saving_kib": private_pss - shared_pss,
                    "saving_percent": round(
                        100.0 * (private_pss - shared_pss) / private_pss, 3
                    )
                    if private_pss
                    else None,
                    "shared_median_mapping_pss_kib": shared_condition["medians"][
                        "mapping_pss_kib"
                    ],
                    "private_median_mapping_pss_kib": private_condition["medians"][
                        "mapping_pss_kib"
                    ],
                    "shared_sum_mapping_rss_kib": shared_condition["sums"][
                        "mapping_rss_kib"
                    ],
                    "private_sum_mapping_rss_kib": private_condition["sums"][
                        "mapping_rss_kib"
                    ],
                    "shared_median_anonymous_pss_kib": shared_condition["medians"][
                        "anonymous_pss_kib"
                    ],
                    "private_median_anonymous_pss_kib": private_condition["medians"][
                        "anonymous_pss_kib"
                    ],
                    "shared_median_rollup_rss_kib": shared_condition["medians"][
                        "rollup_rss_kib"
                    ],
                    "private_median_rollup_rss_kib": private_condition["medians"][
                        "rollup_rss_kib"
                    ],
                }
        report["sharing"] = sharing

        abort_probes = {}
        for runtime in RUNTIMES:
            abort_probes[runtime] = run_abort_probe(
                runtimes[runtime], addon, shared_path, expected, scratch
            )
        report["abort_probe"] = abort_probes

        resources_unchanged = (
            sha256_file(shared_path) == expected
            and all(sha256_file(path) == expected for path in private_paths)
        )
        all_pids = [pid for condition in conditions for pid in condition["pids"]]
        lingering_condition_pids = [
            pid for pid in all_pids if Path(f"/proc/{pid}").exists()
        ]
        lingering = lingering_worker_pids()
        report["cleanup"] = {
            "worker_processes_spawned": len(all_pids) + len(abort_probes),
            "condition_pids_gone": not lingering_condition_pids,
            "lingering_condition_pids": lingering_condition_pids,
            "lingering_worker_pids": lingering,
            "resources_unchanged": resources_unchanged,
            "abort_probe_ok": all(item["ok"] for item in abort_probes.values()),
            "scratch_dir": str(scratch),
            "scratch_removed": False,
        }
    finally:
        terminate_workers(all_workers)
        # Defensive cleanup for any unexpected worker spawned before tracking.
        shutil.rmtree(scratch, ignore_errors=True)

    report["cleanup"]["scratch_removed"] = not scratch.exists()
    report["cleanup"]["scratch_exists"] = scratch.exists()

    condition_checks = []
    expected_keys = {
        (runtime, concurrency, arm)
        for runtime in RUNTIMES
        for concurrency in CONCURRENCIES
        for arm in ARMS
    }
    actual_keys = {
        (item["runtime"], item["concurrency"], item["arm"])
        for item in report["conditions"]
    }
    condition_checks.append(
        {"name": "all_12_conditions_present", "ok": expected_keys == actual_keys}
    )
    condition_checks.append(
        {
            "name": "all_conditions_ok",
            "ok": all(item["checks_ok"] for item in report["conditions"]),
        }
    )
    for item in report["conditions"]:
        condition_checks.append(
            {
                "name": f"condition_{item['runtime']}_c{item['concurrency']}_{item['arm']}",
                "ok": item["checks_ok"],
                "failed": [check["name"] for check in item["checks"] if not check["ok"]],
            }
        )
    sharing_checks = []
    for runtime in RUNTIMES:
        for concurrency in CONCURRENCIES:
            item = report["sharing"][runtime][str(concurrency)]
            ratio = item["ratio_private_over_shared"] or 0.0
            sharing_checks.append(
                {
                    "name": f"sharing_ratio_{runtime}_c{concurrency}",
                    "ok": 0.8 * concurrency <= ratio <= 1.2 * concurrency,
                    "ratio": ratio,
                    "expected_n": concurrency,
                }
            )
    negative_ok = all(
        report["negative_controls"][runtime]["all_rejected"] for runtime in RUNTIMES
    )
    extra_checks = [
        {
            "name": "resource_at_least_16_mib",
            "ok": report["resource"]["size_bytes"] >= 16 * 1024 * 1024,
            "value": report["resource"]["size_bytes"],
        },
        {
            "name": "resource_file_immutable_and_unchanged",
            "ok": report["cleanup"]["resources_unchanged"],
        },
        {
            "name": "private_inodes_distinct",
            "ok": report["resource"]["private_inodes_distinct"],
        },
        {
            "name": "integration_node_ok",
            "ok": report["integration"]["node"]["ok"],
        },
        {
            "name": "integration_bun_ok",
            "ok": report["integration"]["bun"]["ok"],
        },
        {
            "name": "negative_controls_rejected",
            "ok": negative_ok,
        },
        {
            "name": "parent_cleanup",
            "ok": report["cleanup"]["condition_pids_gone"]
            and not report["cleanup"]["lingering_worker_pids"]
            and report["cleanup"]["abort_probe_ok"]
            and report["cleanup"]["scratch_removed"],
            "cleanup": report["cleanup"],
        },
        {
            "name": "read_only_vma_perms",
            "ok": all(
                sample["mapping"]["perms"] == ["r--s"]
                for condition in report["conditions"]
                for worker in condition["workers"]
                for sample in worker["samples"]
            ),
        },
        {
            "name": "private_state_isolation_all_workers",
            "ok": all(
                worker["checks_ok"]
                for condition in report["conditions"]
                for worker in condition["workers"]
            ),
        },
        {
            "name": "anonymous_process_pss_nonzero",
            "ok": all(
                condition["medians"]["anonymous_pss_kib"] > 0
                for condition in report["conditions"]
            ),
        },
    ]
    report["checks"] = (
        condition_checks + sharing_checks + extra_checks
    )
    report["all_ok"] = all(item["ok"] for item in report["checks"])
    out = HERE / "report.json"
    out.write_text(json.dumps(report, indent=2) + "\n")
    summary = {
        "all_ok": report["all_ok"],
        "failed": [item["name"] for item in report["checks"] if not item["ok"]],
        "sharing": report["sharing"],
        "cleanup": report["cleanup"],
        "output": str(out),
    }
    print(json.dumps(summary, indent=2))
    return 0 if report["all_ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
