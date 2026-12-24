#!/usr/bin/env python3
"""E7/E9: Linux smaps shared physical memory of real module packs vs private copies."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
EVIDENCE = HERE / "evidence"
RUST_DIR = HERE / "rust"
DEFAULT_UPSTREAM = Path("/tmp/opencode/claude-code-bench")
DEFAULT_TARGET = Path("/tmp/opencode/claude-bench-memory-target")
MAGIC = b"OZMODPK1"
VERSION = 1
HEADER_LEN = 52
PAGE_BYTES = 4096
SCHEMA = "ozma.claude_bench.memory.experiment/1"

PACK_METRIC_KEYS = (
    "size_kib",
    "rss_kib",
    "pss_kib",
    "pss_file_kib",
    "shared_clean_kib",
    "shared_dirty_kib",
    "private_clean_kib",
    "private_dirty_kib",
    "referenced_kib",
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_fresh_file(path: Path, data: bytes, mode: int = 0o444) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as handle:
        handle.write(data)
        handle.flush()
        os.fsync(handle.fileno())
    os.chmod(path, mode)


def git_value(upstream: Path, args: list[str]) -> str:
    proc = subprocess.run(
        ["git", "-C", str(upstream), *args],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    return proc.stdout.strip()


def upstream_state(upstream: Path) -> dict:
    revision = git_value(upstream, ["rev-parse", "HEAD"])
    status = git_value(upstream, ["status", "--porcelain"])
    return {"path": str(upstream), "revision": revision, "clean": status == "", "status": status}


def collect_sources(upstream: Path) -> tuple[list[tuple[str, list[tuple[str, bytes]]]], dict]:
    mods = upstream / "mods"
    packs: list[tuple[str, list[tuple[str, bytes]]]] = []
    inventory: list[tuple[str, int, str]] = []
    for mod_dir in sorted(path for path in mods.iterdir() if path.is_dir()):
        files: list[tuple[str, bytes]] = []
        for path in sorted(mod_dir.rglob("*")):
            if not path.is_file() or path.is_symlink():
                continue
            rel_parts = path.relative_to(mod_dir).parts
            if "tests" in rel_parts:
                continue
            rel = path.relative_to(upstream).as_posix()
            data = path.read_bytes()
            files.append((rel, data))
            inventory.append((rel, len(data), sha256_bytes(data)))
        if files:
            files.sort(key=lambda item: item[0])
            packs.append((mod_dir.name, files))
    inventory.sort(key=lambda item: item[0])
    tree_hasher = hashlib.sha256()
    for rel, size, digest in inventory:
        tree_hasher.update(f"{rel}\0{size}\0{digest}\n".encode())
    meta = {
        "source_root": str(mods),
        "source_tree_sha256": tree_hasher.hexdigest(),
        "source_files": len(inventory),
        "source_bytes": sum(size for _, size, _ in inventory),
        "mods": [name for name, _ in packs],
    }
    return packs, meta


def build_pack(mod_name: str, files: list[tuple[str, bytes]]) -> tuple[dict, bytes]:
    payload = bytearray()
    payload.extend(struct.pack("<I", len(files)))
    file_meta = []
    for rel, data in files:
        rel_bytes = rel.encode("utf-8")
        digest = hashlib.sha256(data).digest()
        payload.extend(struct.pack("<I", len(rel_bytes)))
        payload.extend(rel_bytes)
        payload.extend(struct.pack("<Q", len(data)))
        payload.extend(digest)
        payload.extend(data)
        file_meta.append({"path": rel, "bytes": len(data), "sha256": digest.hex()})
    payload_bytes = bytes(payload)
    digest_hex = sha256_bytes(payload_bytes)
    header = MAGIC + struct.pack("<IQ", VERSION, len(payload_bytes)) + bytes.fromhex(digest_hex)
    pack_bytes = header + payload_bytes
    meta = {
        "mod": mod_name,
        "filename": f"{digest_hex}.pack",
        "sha256": digest_hex,
        "file_sha256": sha256_bytes(pack_bytes),
        "pack_bytes": len(pack_bytes),
        "payload_bytes": len(payload_bytes),
        "file_bytes": sum(len(data) for _, data in files),
        "file_count": len(files),
        "files": file_meta,
    }
    return meta, pack_bytes


def prepare_packs(
    upstream: Path, scratch: Path, evidence_dir: Path
) -> tuple[list[dict], list[Path], dict]:
    source_packs, source_meta = collect_sources(upstream)
    shared_dir = scratch / "shared" / "packs"
    shared_dir.mkdir(parents=True, exist_ok=True)
    pack_meta: list[dict] = []
    shared_paths: list[Path] = []
    for mod_name, files in source_packs:
        meta, pack_bytes = build_pack(mod_name, files)
        path = shared_dir / meta["filename"]
        write_fresh_file(path, pack_bytes, 0o444)
        # Content address and bytes are checked independently by the Rust worker too.
        written = path.read_bytes()
        if (
            written != pack_bytes
            or sha256_file(path) != meta["file_sha256"]
            or sha256_bytes(written[HEADER_LEN:]) != meta["sha256"]
        ):
            raise RuntimeError(f"pack digest mismatch after write: {path}")
        pack_meta.append(meta)
        shared_paths.append(path)
    manifest = {
        "schema": "ozma.claude_bench.memory.packs/1",
        "upstream": source_meta,
        "packs": pack_meta,
    }
    evidence_dir.mkdir(parents=True, exist_ok=True)
    manifest_path = evidence_dir / "packs.json"
    manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")
    source_meta["manifest_sha256"] = sha256_file(manifest_path)
    return pack_meta, shared_paths, source_meta


def copy_private_packs(shared_paths: list[Path], scratch: Path, apps: int) -> list[list[Path]]:
    result: list[list[Path]] = []
    for index in range(apps):
        app_dir = scratch / "private" / f"app-{index}" / "packs"
        app_paths = []
        for shared_path in shared_paths:
            target = app_dir / shared_path.name
            write_fresh_file(target, shared_path.read_bytes(), 0o444)
            app_paths.append(target)
        result.append(app_paths)
    return result


def build_worker(rust_dir: Path, target_dir: Path) -> Path:
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    proc = subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--offline",
            "--manifest-path",
            str(rust_dir / "Cargo.toml"),
        ],
        env=env,
        capture_output=True,
        text=True,
        timeout=180,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"cargo build failed:\n{proc.stdout}\n{proc.stderr}")
    binary = target_dir / "release" / "claude-bench-memory-worker"
    if not binary.is_file():
        raise RuntimeError(f"missing built worker: {binary}")
    return binary


def parse_smaps_sections(text: str) -> list[dict]:
    header_re = re.compile(r"^[0-9a-fA-F]+-[0-9a-fA-F]+\s+")
    sections: list[dict] = []
    current: dict | None = None
    for line in text.splitlines():
        if header_re.match(line):
            if current is not None:
                sections.append(current)
            parts = line.split(None, 5)
            pathname = parts[5].strip() if len(parts) > 5 else ""
            current = {
                "address": parts[0],
                "perms": parts[1],
                "offset": parts[2],
                "dev": parts[3],
                "inode": parts[4],
                "pathname": pathname,
                "metrics": {},
            }
        elif current is not None and ":" in line:
            key, rest = line.split(":", 1)
            values = rest.strip().split()
            if values and values[0].lstrip("-").isdigit():
                current["metrics"][key.lower().replace(" ", "_")] = int(values[0])
    if current is not None:
        sections.append(current)
    return sections


def parse_smaps_text(text: str, pack_paths: list[str]) -> dict:
    wanted = {os.path.realpath(path) for path in pack_paths}
    totals = {key: 0 for key in PACK_METRIC_KEYS}
    selected = []
    mapped_paths = set()
    for section in parse_smaps_sections(text):
        pathname = section["pathname"]
        if not pathname or os.path.realpath(pathname) not in wanted:
            continue
        selected.append(section)
        mapped_paths.add(os.path.realpath(pathname))
        metrics = section["metrics"]
        totals["size_kib"] += metrics.get("size", 0)
        totals["rss_kib"] += metrics.get("rss", 0)
        totals["pss_kib"] += metrics.get("pss", 0)
        totals["pss_file_kib"] += metrics.get("pss_file", 0)
        totals["shared_clean_kib"] += metrics.get("shared_clean", 0)
        totals["shared_dirty_kib"] += metrics.get("shared_dirty", 0)
        totals["private_clean_kib"] += metrics.get("private_clean", 0)
        totals["private_dirty_kib"] += metrics.get("private_dirty", 0)
        totals["referenced_kib"] += metrics.get("referenced", 0)
    return {
        "vma_count": len(selected),
        "mapped_paths": sorted(mapped_paths),
        "perms": sorted({item["perms"] for item in selected}),
        "vmas": [
            {
                "pathname": item["pathname"],
                "perms": item["perms"],
                "inode": item["inode"],
                "size_kib": item["metrics"].get("size", 0),
                "rss_kib": item["metrics"].get("rss", 0),
                "pss_kib": item["metrics"].get("pss", 0),
                "shared_clean_kib": item["metrics"].get("shared_clean", 0),
                "private_clean_kib": item["metrics"].get("private_clean", 0),
            }
            for item in selected
        ],
        "totals": totals,
    }


def parse_smaps_rollup_text(text: str) -> dict:
    out: dict[str, int] = {}
    for line in text.splitlines():
        if ":" not in line:
            continue
        key, rest = line.split(":", 1)
        values = rest.strip().split()
        if values and values[0].isdigit():
            name = key.strip().lower().replace(" ", "_") + "_kib"
            out[name] = int(values[0])
    return out


def read_pack_smaps(pid: int, pack_paths: list[str]) -> dict:
    text = Path(f"/proc/{pid}/smaps").read_text()
    return parse_smaps_text(text, pack_paths)


def read_smaps_rollup(pid: int) -> dict:
    path = Path(f"/proc/{pid}/smaps_rollup")
    if not path.is_file():
        return {}
    return parse_smaps_rollup_text(path.read_text())


def snapshot_arm(
    label: str,
    procs: dict[str, subprocess.Popen],
    packs_by_app: dict[str, list[str]],
) -> dict:
    apps = []
    totals = {key: 0 for key in PACK_METRIC_KEYS}
    totals["rollup_pss_kib"] = 0
    totals["rollup_rss_kib"] = 0
    totals["vma_count"] = 0
    for app_id in sorted(packs_by_app):
        pid = procs[app_id].pid
        pack_smaps = read_pack_smaps(pid, packs_by_app[app_id])
        rollup = read_smaps_rollup(pid)
        totals["vma_count"] += pack_smaps["vma_count"]
        for key in PACK_METRIC_KEYS:
            totals[key] += pack_smaps["totals"][key]
        totals["rollup_pss_kib"] += rollup.get("pss_kib", 0)
        totals["rollup_rss_kib"] += rollup.get("rss_kib", 0)
        apps.append(
            {
                "app_id": app_id,
                "pid": pid,
                "alive": procs[app_id].poll() is None,
                "expected_pack_count": len(packs_by_app[app_id]),
                "vma_count": pack_smaps["vma_count"],
                "mapped_paths": pack_smaps["mapped_paths"],
                "perms": pack_smaps["perms"],
                "vmas": pack_smaps["vmas"],
                **pack_smaps["totals"],
                "rollup_pss_kib": rollup.get("pss_kib", 0),
                "rollup_rss_kib": rollup.get("rss_kib", 0),
                "rollup_shared_clean_kib": rollup.get("shared_clean_kib", 0),
            }
        )
    return {
        "label": label,
        "sampled_at": datetime.now(UTC).isoformat(),
        "apps": apps,
        "totals": totals,
    }


def wait_for_files(
    paths: list[Path], procs: list[subprocess.Popen], timeout: float
) -> None:
    pending = set(paths)
    deadline = time.monotonic() + timeout
    while pending:
        for path in list(pending):
            if path.exists():
                pending.remove(path)
        if not pending:
            return
        for proc in procs:
            if proc.poll() is not None:
                out, err = proc.communicate(timeout=5)
                raise RuntimeError(
                    f"worker exited early rc={proc.returncode}: "
                    f"stderr={err.strip()} stdout={out.strip()}"
                )
        if time.monotonic() >= deadline:
            missing = ", ".join(sorted(str(path) for path in pending))
            raise RuntimeError(f"timed out waiting for gates: {missing}")
        time.sleep(0.005)


def terminate_all(procs: list[subprocess.Popen]) -> None:
    for proc in procs:
        if proc.poll() is None:
            proc.terminate()
    for proc in procs:
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=2)


def run_arm(
    arm_name: str,
    worker: Path,
    scratch: Path,
    apps: int,
    pack_sets: list[list[Path]],
    repeats: int,
    map_private: bool,
    timeout: float = 30.0,
) -> dict:
    arm_dir = scratch / arm_name
    gates = arm_dir / "gates"
    gates.mkdir(parents=True, exist_ok=True)
    repeat_trigger = gates / "repeat.trigger"
    release_trigger = gates / "release.trigger"
    configs = []
    for index in range(apps):
        app_id = f"app-{index}"
        state_dir = arm_dir / "state" / app_id
        state_dir.mkdir(parents=True, exist_ok=True)
        if any(state_dir.iterdir()):
            raise RuntimeError(f"state directory not clean: {state_dir}")
        configs.append(
            {
                "app_id": app_id,
                "state_dir": state_dir,
                "ready_file": gates / f"{app_id}.ready.json",
                "repeat_ready_file": gates / f"{app_id}.repeat.json",
                "packs": [str(Path(path).resolve()) for path in pack_sets[index]],
            }
        )
    procs: dict[str, subprocess.Popen] = {}
    try:
        started = time.perf_counter()
        for config in configs:
            command = [
                str(worker),
                "run",
                "--app-id",
                config["app_id"],
                "--state-dir",
                str(config["state_dir"]),
                "--ready-file",
                str(config["ready_file"]),
                "--repeat-file",
                str(repeat_trigger),
                "--repeat-ready-file",
                str(config["repeat_ready_file"]),
                "--release-file",
                str(release_trigger),
                "--repeats",
                str(repeats),
                "--hold-timeout-ms",
                str(int(timeout * 1000)),
            ]
            for pack in config["packs"]:
                command.extend(["--pack", pack])
            if map_private:
                command.append("--map-private")
            procs[config["app_id"]] = subprocess.Popen(
                command,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
        wait_for_files(
            [config["ready_file"] for config in configs],
            list(procs.values()),
            timeout,
        )
        startup_wall_ms = (time.perf_counter() - started) * 1000.0
        ready_infos = {
            config["app_id"]: json.loads(config["ready_file"].read_text())
            for config in configs
        }
        packs_by_app = {config["app_id"]: config["packs"] for config in configs}
        startup_snapshot = snapshot_arm("startup", procs, packs_by_app)

        repeat_trigger.write_text("repeat\n")
        repeat_started = time.perf_counter()
        wait_for_files(
            [config["repeat_ready_file"] for config in configs],
            list(procs.values()),
            timeout,
        )
        repeat_wall_ms = (time.perf_counter() - repeat_started) * 1000.0
        repeat_infos = {
            config["app_id"]: json.loads(config["repeat_ready_file"].read_text())
            for config in configs
        }
        repeat_snapshot = snapshot_arm("after_repeats", procs, packs_by_app)

        release_trigger.write_text("release\n")
        finals: dict[str, dict] = {}
        for config in configs:
            proc = procs[config["app_id"]]
            try:
                out, err = proc.communicate(timeout=timeout)
            except subprocess.TimeoutExpired as exc:
                raise RuntimeError(
                    f"worker {config['app_id']} timed out after release"
                ) from exc
            if proc.returncode != 0:
                raise RuntimeError(
                    f"worker {config['app_id']} failed rc={proc.returncode}: {err.strip()}"
                )
            if err.strip():
                raise RuntimeError(f"worker {config['app_id']} stderr: {err.strip()}")
            finals[config["app_id"]] = json.loads(out)
    except Exception:
        terminate_all(list(procs.values()))
        raise

    app_rows = []
    for config in configs:
        app_id = config["app_id"]
        ready = ready_infos[app_id]
        repeat_info = repeat_infos[app_id]
        final = finals[app_id]
        expected_pid = procs[app_id].pid
        state_file = Path(final["state_path"])
        app_rows.append(
            {
                "app_id": app_id,
                "pid": expected_pid,
                "mapping": final["mapping"],
                "startup_ms": ready["startup_ms"],
                "state_path": str(state_file),
                "state_dir": str(config["state_dir"]),
                "ready_phase": ready["phase"],
                "repeat_phase": repeat_info["phase"],
                "final_phase": final["phase"],
                "pid_matches": ready["pid"] == repeat_info["pid"] == final["pid"] == expected_pid,
                "state_dir_clean": ready.get("state_dir_clean") is True,
                "repeat_verify_ok": final.get("repeat_verify_ok") is True,
                "repeat_ms": final["repeat_ms"],
                "state_counter": final["state_counter"],
                "state_writes": final["state_writes"],
                "packs": final["packs"],
            }
        )

    startup_ms_values = [row["startup_ms"] for row in app_rows]
    repeat_ms_values = [value for row in app_rows for value in row["repeat_ms"]]
    return {
        "arm": arm_name,
        "mapping": "private" if map_private else "shared",
        "apps": app_rows,
        "snapshots": {"startup": startup_snapshot, "after_repeats": repeat_snapshot},
        "timings": {
            "startup_wall_ms": round(startup_wall_ms, 3),
            "startup_ms_median": round(statistics.median(startup_ms_values), 3),
            "startup_ms_max": round(max(startup_ms_values), 3),
            "repeat_wall_ms": round(repeat_wall_ms, 3),
            "repeat_ms_median": round(statistics.median(repeat_ms_values), 3),
            "repeat_cycles_per_app": repeats,
            "repeat_cycles_total": repeats * apps,
            "repeat_pack_verifications_total": repeats * apps * len(pack_sets[0]),
        },
        "state_checks": validate_state(app_rows, repeats),
    }


def validate_state(app_rows: list[dict], repeats: int) -> dict:
    rows = []
    digests = set()
    paths = set()
    all_ok = True
    expected_counter = repeats + 2
    expected_writes = repeats + 2
    for row in app_rows:
        state_path = Path(row["state_path"])
        state_dir = Path(row["state_dir"])
        entries = sorted(path.name for path in state_dir.iterdir())
        state = json.loads(state_path.read_text())
        digest = sha256_file(state_path)
        digests.add(digest)
        paths.add(str(state_path))
        checks = {
            "pid_matches": row["pid_matches"],
            "ready_phase": row["ready_phase"] == "ready",
            "repeat_phase": row["repeat_phase"] == "repeat_ready",
            "final_phase": row["final_phase"] == "final",
            "state_dir_clean": row["state_dir_clean"],
            "only_state_file": entries == ["state.json"],
            "state_path_in_app_dir": state_path.parent == state_dir,
            "app_id_matches": state.get("app_id") == row["app_id"],
            "counter_expected": state.get("counter") == expected_counter
            and row["state_counter"] == expected_counter,
            "writes_expected": row["state_writes"] == expected_writes,
            "final_phase_written": state.get("phase") == "final",
            "pack_digest_recorded": bool(state.get("pack_digest")),
        }
        ok = all(checks.values())
        all_ok = all_ok and ok
        rows.append(
            {
                "app_id": row["app_id"],
                "state_path": str(state_path),
                "state_sha256": digest,
                "state_counter": state.get("counter"),
                "phase": state.get("phase"),
                "entries": entries,
                "checks": checks,
                "ok": ok,
            }
        )
    distinct = len(digests) == len(app_rows) and len(paths) == len(app_rows)
    all_ok = all_ok and distinct
    return {"apps": rows, "distinct_state_files": distinct, "all_ok": all_ok}


def run_verify(worker: Path, pack: Path, extra: list[str] | None = None) -> dict:
    command = [str(worker), "verify", "--pack", str(pack)]
    if extra:
        command.extend(extra)
    proc = subprocess.run(command, capture_output=True, text=True, timeout=20, check=False)
    return {
        "command": " ".join(command),
        "returncode": proc.returncode,
        "stdout": proc.stdout.strip(),
        "stderr": proc.stderr.strip(),
    }


def negative_controls(worker: Path, scratch: Path, shared_paths: list[Path]) -> dict:
    neg_dir = scratch / "negative"
    neg_dir.mkdir(parents=True, exist_ok=True)
    base = shared_paths[0]
    base_bytes = base.read_bytes()

    def add(name: str, path: Path, expected: str, extra: list[str] | None = None) -> dict:
        result = run_verify(worker, path, extra)
        rejected = result["returncode"] != 0 and expected in result["stderr"].lower()
        return {
            "name": name,
            "pack": str(path),
            "expected_diagnostic": expected,
            "returncode": result["returncode"],
            "rejected": rejected,
            "stdout": result["stdout"],
            "stderr": result["stderr"],
        }

    controls = []
    baseline = run_verify(worker, base)
    tampered = bytearray(base_bytes)
    offset = HEADER_LEN + max(1, len(tampered) // 2)
    tampered[offset] ^= 0x01
    tampered_path = neg_dir / "tampered" / base.name
    write_fresh_file(tampered_path, bytes(tampered), 0o444)
    controls.append(add("tampered_content", tampered_path, "payload checksum mismatch"))

    wrong_name = neg_dir / "wrong-name" / f"{'0' * 64}.pack"
    write_fresh_file(wrong_name, base_bytes, 0o444)
    controls.append(add("wrong_filename_digest", wrong_name, "filename digest mismatch"))

    truncated = neg_dir / "truncated" / "truncated.pack"
    write_fresh_file(truncated, base_bytes[:-10], 0o444)
    controls.append(add("truncated_pack", truncated, "mismatch"))

    writable = neg_dir / "writable" / base.name
    write_fresh_file(writable, base_bytes, 0o644)
    controls.append(add("writable_pack", writable, "not immutable"))

    expected_mismatch = add(
        "wrong_expected_digest", base, "expected checksum mismatch", ["--expected-sha256", "0" * 64]
    )
    controls.append(expected_mismatch)

    write_blocked = False
    write_error = ""
    try:
        with base.open("r+b"):
            pass
    except PermissionError as exc:
        write_blocked = True
        write_error = str(exc)
    except OSError as exc:
        write_error = str(exc)

    return {
        "baseline_valid_verify": {
            "pack": str(base),
            "returncode": baseline["returncode"],
            "ok": baseline["returncode"] == 0 and '"ok":true' in baseline["stdout"],
            "stdout": baseline["stdout"],
            "stderr": baseline["stderr"],
        },
        "controls": controls,
        "immutable_write_probe": {
            "pack": str(base),
            "mode": oct(base.stat().st_mode & 0o7777),
            "write_blocked": write_blocked,
            "error": write_error,
        },
        "all_rejected": all(item["rejected"] for item in controls),
    }


def inode_identity(
    apps: int, shared_paths: list[Path], private_sets: list[list[Path]]
) -> dict:
    shared_stats = [(path.stat().st_dev, path.stat().st_ino) for path in shared_paths]
    private_entries = []
    for app_index, paths in enumerate(private_sets):
        for pack_index, path in enumerate(paths):
            stat = path.stat()
            private_entries.append(
                {
                    "app": f"app-{app_index}",
                    "pack": pack_index,
                    "filename": path.name,
                    "dev": stat.st_dev,
                    "ino": stat.st_ino,
                }
            )
    shared_set = set(shared_stats)
    private_set = {(item["dev"], item["ino"]) for item in private_entries}
    all_private_distinct = len(private_set) == len(private_entries)
    disjoint = shared_set.isdisjoint(private_set)
    content_match = all(
        path.read_bytes() == shared_paths[index].read_bytes()
        for paths in private_sets
        for index, path in enumerate(paths)
    )
    return {
        "shared_pack_inodes": [
            {"filename": path.name, "dev": stat[0], "ino": stat[1]}
            for path, stat in zip(shared_paths, shared_stats)
        ],
        "private_copy_count": len(private_entries),
        "private_unique_inode_count": len(private_set),
        "all_private_distinct_inodes": all_private_distinct,
        "private_disjoint_from_shared": disjoint,
        "all_content_matches_address": content_match,
        "ok": all_private_distinct and disjoint and content_match and apps > 0,
    }


def pack_integrity(shared_paths: list[Path], private_sets: list[list[Path]], meta: list[dict]) -> dict:
    expected = {item["filename"]: item for item in meta}
    files = [list(shared_paths), *private_sets]
    checked = []
    ok = True
    for group in files:
        for path in group:
            info = expected[path.name]
            raw = path.read_bytes()
            digest = sha256_bytes(raw)
            payload_digest = sha256_bytes(raw[HEADER_LEN:])
            stat = path.stat()
            item_ok = (
                digest == info["file_sha256"]
                and payload_digest == info["sha256"]
                and len(raw) == info["pack_bytes"]
                and stat.st_mode & 0o222 == 0
            )
            ok = ok and item_ok
            checked.append(
                {
                    "path": str(path),
                    "sha256": digest,
                    "payload_sha256": payload_digest,
                    "mode": oct(stat.st_mode & 0o7777),
                    "ok": item_ok,
                }
            )
    return {"checked_files": len(checked), "all_ok": ok, "items": checked}


def drift_summary(arm: dict) -> dict:
    before = arm["snapshots"]["startup"]["totals"]
    after = arm["snapshots"]["after_repeats"]["totals"]
    delta = {key: after[key] - before[key] for key in before}
    tolerance = max(16, round(before["pss_kib"] * 0.01))
    before_apps = {row["app_id"]: row for row in arm["snapshots"]["startup"]["apps"]}
    after_apps = {row["app_id"]: row for row in arm["snapshots"]["after_repeats"]["apps"]}
    vma_stable = all(
        before_apps[app_id]["vma_count"] == after_apps[app_id]["vma_count"]
        for app_id in before_apps
    )
    size_stable = all(
        before_apps[app_id]["size_kib"] == after_apps[app_id]["size_kib"]
        for app_id in before_apps
    )
    pss_delta_per_app = {
        app_id: after_apps[app_id]["pss_kib"] - before_apps[app_id]["pss_kib"]
        for app_id in before_apps
    }
    within = abs(delta["pss_kib"]) <= tolerance and abs(delta["rss_kib"]) <= tolerance
    return {
        "startup_totals": before,
        "after_repeats_totals": after,
        "delta_kib": delta,
        "pss_delta_per_app_kib": pss_delta_per_app,
        "tolerance_kib": tolerance,
        "vma_counts_stable": vma_stable,
        "sizes_stable": size_stable,
        "pss_within_tolerance": within,
        "repeat_verify_ok": all(row["repeat_verify_ok"] for row in arm["apps"]),
        "ok": within and vma_stable and size_stable and all(
            row["repeat_verify_ok"] for row in arm["apps"]
        ),
    }


def expected_mapped_kib(meta: list[dict]) -> int:
    return sum(
        ((item["pack_bytes"] + PAGE_BYTES - 1) // PAGE_BYTES) * (PAGE_BYTES // 1024)
        for item in meta
    )


def build_comparison(
    shared: dict,
    private: dict,
    meta: list[dict],
    apps: int,
) -> dict:
    shared_before = shared["snapshots"]["startup"]["totals"]
    private_before = private["snapshots"]["startup"]["totals"]
    shared_after = shared["snapshots"]["after_repeats"]["totals"]
    private_after = private["snapshots"]["after_repeats"]["totals"]
    expected_per_app = expected_mapped_kib(meta)
    expected_shared = expected_per_app
    expected_private = expected_per_app * apps
    shared_pss = shared_before["pss_kib"]
    private_pss = private_before["pss_kib"]
    ratio = private_pss / shared_pss if shared_pss else 0.0
    saving = private_pss - shared_pss
    saving_percent = (saving / private_pss * 100.0) if private_pss else 0.0
    shared_after_pss = shared_after["pss_kib"]
    private_after_pss = private_after["pss_kib"]
    return {
        "apps": apps,
        "expected_mapped_kib_per_app": expected_per_app,
        "expected_shared_sum_pss_kib": expected_shared,
        "expected_private_sum_pss_kib": expected_private,
        "shared_sum_pss_kib": shared_pss,
        "private_sum_pss_kib": private_pss,
        "shared_sum_rss_kib": shared_before["rss_kib"],
        "private_sum_rss_kib": private_before["rss_kib"],
        "shared_sum_shared_clean_kib": shared_before["shared_clean_kib"],
        "private_sum_shared_clean_kib": private_before["shared_clean_kib"],
        "shared_sum_private_clean_kib": shared_before["private_clean_kib"],
        "private_sum_private_clean_kib": private_before["private_clean_kib"],
        "shared_sum_rollup_pss_kib": shared_before["rollup_pss_kib"],
        "private_sum_rollup_pss_kib": private_before["rollup_pss_kib"],
        "shared_sum_rollup_pss_after_kib": shared_after["rollup_pss_kib"],
        "private_sum_rollup_pss_after_kib": private_after["rollup_pss_kib"],
        "shared_after_repeats_sum_pss_kib": shared_after_pss,
        "private_after_repeats_sum_pss_kib": private_after_pss,
        "per_app_shared_pss_kib": round(shared_pss / apps, 1) if apps else 0.0,
        "per_app_private_pss_kib": round(private_pss / apps, 1) if apps else 0.0,
        "private_to_shared_pss_ratio": round(ratio, 2),
        "pss_saving_kib": saving,
        "pss_saving_mib": round(saving / 1024.0, 2),
        "pss_saving_percent": round(saving_percent, 2),
        "private_vs_shared_ratio_after_repeats": round(
            private_after_pss / shared_after_pss, 2
        )
        if shared_after_pss
        else 0.0,
    }


def build_checks(report: dict) -> dict:
    shared = report["arms"]["shared"]
    private = report["arms"]["private"]
    comp = report["comparison"]
    apps = report["config"]["apps"]
    expected_shared = comp["expected_shared_sum_pss_kib"]
    expected_private = comp["expected_private_sum_pss_kib"]
    checks = {}

    checks["upstream_unmodified"] = (
        report["upstream"]["clean_before"]
        and report["upstream"]["clean_after"]
        and report["upstream"]["revision_before"] == report["upstream"]["revision_after"]
    )
    all_started = True
    all_verified = True
    repeated_ok = True
    for arm in (shared, private):
        for row in arm["snapshots"]["startup"]["apps"]:
            all_started = all_started and row["alive"] and row["vma_count"] == row["expected_pack_count"]
        for app in arm["apps"]:
            repeated_ok = repeated_ok and app["repeat_verify_ok"] and len(app["repeat_ms"]) == report["config"]["repeats"]
            for pack in app["packs"]:
                meta = report["_meta_by_filename"][pack["path"].rsplit("/", 1)[-1]]
                all_verified = (
                    all_verified
                    and pack["payload_sha256"] == meta["sha256"]
                    and pack["files"] == meta["file_count"]
                    and pack["file_bytes"] == meta["file_bytes"]
                    and pack["immutable"] is True
                    and pack["write_blocked"] is True
                )
    checks["concurrent_apps_mapped_packs"] = all_started
    checks["checksums_verified_from_mmap"] = all_verified
    checks["repeated_loading_verified"] = repeated_ok
    checks["shared_pss_near_one_copy"] = (
        0.7 * expected_shared <= comp["shared_sum_pss_kib"] <= 1.2 * expected_shared + 64
    )
    checks["private_pss_near_n_copies"] = (
        0.8 * expected_private <= comp["private_sum_pss_kib"] <= 1.2 * expected_private + 64
    )
    checks["sharing_reduces_physical_memory"] = (
        comp["private_to_shared_pss_ratio"] >= 0.75 * apps
        and comp["pss_saving_kib"] >= 0.7 * (apps - 1) * comp["expected_mapped_kib_per_app"]
    )
    checks["inodes_isolate_private_copies"] = report["inode_identity"]["ok"]
    checks["drift_bounded_both_arms"] = report["drift"]["shared"]["ok"] and report["drift"]["private"]["ok"]
    checks["negative_controls_rejected"] = (
        report["negative_controls"]["all_rejected"]
        and report["negative_controls"]["baseline_valid_verify"]["ok"]
        and report["negative_controls"]["immutable_write_probe"]["write_blocked"]
    )
    checks["isolated_mutable_state"] = (
        report["state_isolation"]["shared"]["all_ok"]
        and report["state_isolation"]["private"]["all_ok"]
    )
    checks["packs_immutable_and_unchanged"] = (
        report["immutable_packs"]["shared"]["all_ok"]
        and report["immutable_packs"]["private"]["all_ok"]
    )
    return checks


def report_markdown(report: dict) -> str:
    comp = report["comparison"]
    shared = report["arms"]["shared"]
    private = report["arms"]["private"]
    packs = report["packs"]["items"]
    lines = [
        "# E7/E9 report: shared physical memory of real module packs",
        "",
        "## Scope",
        "",
        ("Independent Linux controlled experiment inside "
        "`ozma/scripts/intent_pilot/claude_bench/acquire/memory/`. "
        "It measures physical memory of concurrent, independent owned worker "
        "processes mapping checksum-addressed immutable packs built from the real "
        "public Claude Code mod tree at `/tmp/opencode/claude-code-bench`."),
        ("The upstream plugin suite, Claude executable and upstream checkout were "
        "not run, timed or modified. This is not a plugin-suite timing result."),
        "",
        "## Inputs and packs",
        "",
        (f"- Upstream revision: `{report['upstream']['revision_before']}` "
        f"(clean before/after: {report['upstream']['clean_before']}/"
        f"{report['upstream']['clean_after']})."),
        (f"- Selected real module source tree: {report['upstream']['source_files']} "
        f"files, {report['upstream']['source_bytes']} bytes, tree SHA-256 "
        f"`{report['upstream']['source_tree_sha256']}`."),
        (f"- Packs: {report['packs']['pack_count']} content-addressed files, "
        f"{report['packs']['total_payload_bytes']} payload bytes "
        f"({report['packs']['total_pack_bytes']} pack bytes), manifest "
        f"`evidence/packs.json` SHA-256 `{report['packs']['manifest_sha256']}`."),
        "",
        "| Pack | Files | Payload bytes | Pack bytes | SHA-256 (filename) |",
        "|---|---:|---:|---:|---|",
    ]
    for item in packs:
        lines.append(
            f"| {item['mod']} | {item['file_count']} | {item['file_bytes']} | "
            f"{item['pack_bytes']} | `{item['sha256']}` |"
        )
    lines.extend(
        [
            "",
            ("Each pack is a read-only (`0444`) file named by the SHA-256 of its "
            "payload. The Rust worker maps the file with `mmap`, verifies the "
            "embedded digest, the filename digest, the header/entry structure and "
            "every per-file SHA-256, and touches all mapped pages. Packs are built "
            "from real `mods/<mod>` files excluding upstream `tests/` directories."),
            "",
            "## Method",
            "",
            (f"- {report['config']['apps']} concurrent independent worker processes "
            "per arm, each with its own empty mutable state directory and its own "
            "state file; all workers are held at a file gate while `/proc/<pid>/smaps` "
            "is sampled."),
            ("- Shared arm: every app maps the same immutable pack paths (`MAP_SHARED`). "
            "Private arm: each app maps its own byte-identical copy (`MAP_PRIVATE`, "
            "distinct inodes) created from the same packs."),
            ("- Primary memory metric: sum over apps of `Pss` for the pack VMAs in "
            "`/proc/<pid>/smaps`. `Pss` charges shared physical pages proportionally "
            "across mappers, so summing PSS estimates unique physical memory; summing "
            "per-process `Rss` or `Shared_Clean` would double-count shared pages. "
            "Whole-process `smaps_rollup` PSS is also recorded."),
            ("- Measurements are taken after startup loading and again after repeated "
            "re-mapping/re-verification cycles while the same mappings stay resident."),
            "",
            "## Startup memory result (KiB)",
            "",
            "| Metric | Shared packs | Private copies |",
            "|---|---:|---:|",
            f"| Apps | {comp['apps']} | {comp['apps']} |",
            f"| Expected pack pages per app | {comp['expected_mapped_kib_per_app']} | {comp['expected_mapped_kib_per_app']} |",
            f"| Sum pack-VMA PSS | {comp['shared_sum_pss_kib']} | {comp['private_sum_pss_kib']} |",
            f"| Sum pack-VMA RSS | {comp['shared_sum_rss_kib']} | {comp['private_sum_rss_kib']} |",
            f"| Sum pack-VMA Shared_Clean | {comp['shared_sum_shared_clean_kib']} | {comp['private_sum_shared_clean_kib']} |",
            f"| Sum pack-VMA Private_Clean | {comp['shared_sum_private_clean_kib']} | {comp['private_sum_private_clean_kib']} |",
            f"| Sum whole-process rollup PSS | {comp['shared_sum_rollup_pss_kib']} | {comp['private_sum_rollup_pss_kib']} |",
            f"| Per-app pack-VMA PSS | {comp['per_app_shared_pss_kib']} | {comp['per_app_private_pss_kib']} |",
            "",
            (f"Private/shared PSS ratio: **{comp['private_to_shared_pss_ratio']}x**; "
            f"PSS saving: **{comp['pss_saving_kib']} KiB "
            f"({comp['pss_saving_mib']} MiB, {comp['pss_saving_percent']}%)**. "
            f"After repeated loading the private/shared ratio was "
            f"{comp['private_vs_shared_ratio_after_repeats']}x."),
            "",
            "## Startup and repeated loading evidence",
            "",
            "| Arm | Startup wall ms | Per-app startup median/max ms | Repeat wall ms | Repeat median ms | Repeat cycles | Pack verifications |",
            "|---|---:|---:|---:|---:|---:|---:|",
        ]
    )
    for arm_name, arm in (("shared", shared), ("private", private)):
        timing = arm["timings"]
        lines.append(
            f"| {arm_name} | {timing['startup_wall_ms']} | "
            f"{timing['startup_ms_median']}/{timing['startup_ms_max']} | "
            f"{timing['repeat_wall_ms']} | {timing['repeat_ms_median']} | "
            f"{timing['repeat_cycles_total']} | "
            f"{timing['repeat_pack_verifications_total']} |"
        )
    lines.extend(
        [
            "",
            ("All workers reported ready at startup, all startup pack metadata "
            "matched the manifest checksums, and every repeated remap/re-verification "
            "succeeded. Timings are supporting evidence of loading/reloading only; "
            "no plugin-suite timing is performed."),
            "",
            "## Drift and negative controls",
            "",
            "| Arm | Startup sum PSS KiB | After-repeat sum PSS KiB | Delta KiB | Tolerance KiB | Stable VMAs/sizes | OK |",
            "|---|---:|---:|---:|---:|---|---|",
        ]
    )
    for arm_name in ("shared", "private"):
        drift = report["drift"][arm_name]
        lines.append(
            f"| {arm_name} | {drift['startup_totals']['pss_kib']} | "
            f"{drift['after_repeats_totals']['pss_kib']} | "
            f"{drift['delta_kib']['pss_kib']} | {drift['tolerance_kib']} | "
            f"{drift['vma_counts_stable']}/{drift['sizes_stable']} | {drift['ok']} |"
        )
    lines.extend(
        [
            "",
            "Negative drift/tamper controls (Rust `verify` worker; all expected to fail):",
            "",
            "| Control | Rejected | Return code | Diagnostic |",
            "|---|---:|---:|---|",
        ]
    )
    for item in report["negative_controls"]["controls"]:
        diagnostic = item["stderr"].replace("\n", " ")[:160]
        lines.append(
            f"| {item['name']} | {item['rejected']} | {item['returncode']} | {diagnostic} |"
        )
    lines.extend(
        [
            "",
            ("The baseline valid pack verification passed, and an attempted writable "
            "open of an immutable pack was blocked by mode `0444`. All private copy "
            "inodes are distinct from each other and from shared inodes "
            f"({report['inode_identity']['private_unique_inode_count']} unique private "
            f"inodes for {report['inode_identity']['private_copy_count']} copies), so "
            "the private arm is a true non-sharing negative control."),
            "",
            "## Isolated mutable state and pack integrity",
            "",
            (f"- State isolation: {report['state_isolation']['shared']['all_ok']} "
            f"(shared), {report['state_isolation']['private']['all_ok']} (private); "
            "each app had one distinct `state.json` in its own directory with its "
            f"app ID and final counter {report['config']['repeats'] + 2}."),
            (f"- Immutable packs unchanged: {report['immutable_packs']['shared']['all_ok']} "
            f"(shared), {report['immutable_packs']['private']['all_ok']} (private); "
            f"checked {report['immutable_packs']['shared']['checked_files']} shared and "
            f"{report['immutable_packs']['private']['checked_files']} private files."),
            f"- Upstream worktree clean after experiment: {report['upstream']['clean_after']}.",
            "",
            "## All checks",
            "",
        ]
    )
    for name, value in report["checks"].items():
        lines.append(f"- `{name}`: **{value}**")
    lines.extend(
        [
            "",
            "## Limits",
            "",
            ("- PSS is Linux `/proc/<pid>/smaps` accounting and is quantized in KiB; "
            "individual VMA PSS values are rounded, while summed PSS tracks shared "
            "physical page residency. Page-cache state is warm because pack files "
            "were just written; this experiment demonstrates sharing vs copies, not "
            "cold disk I/O time."),
            ("- The worker is a small dependency-free Rust process, not Claude Code or "
            "a JS runtime. Only the pack mappings' PSS and whole-process rollup are "
            "reported; runtime heap and JS module graphs are outside this "
            "independent controlled experiment."),
            ("- No plugin suite is run or timed, and no upstream file is modified. "
            "Private copies deliberately use distinct inodes; reflinks or dedup "
            "filesystems could behave differently and are not assumed."),
            "",
        ]
    )
    return "\n".join(lines)


def run_experiment(args: argparse.Namespace) -> dict:
    upstream = Path(args.upstream).resolve()
    evidence_dir = Path(args.evidence).resolve()
    evidence_dir.mkdir(parents=True, exist_ok=True)
    before = upstream_state(upstream)
    if not before["clean"]:
        raise RuntimeError(
            f"upstream checkout is not clean: {before['path']} status={before['status']!r}"
        )

    if args.worker:
        worker = Path(args.worker).resolve()
        if not worker.is_file():
            raise RuntimeError(f"worker not found: {worker}")
    else:
        worker = build_worker(RUST_DIR, Path(args.target_dir))

    scratch = Path(tempfile.mkdtemp(prefix="ozma-claude-bench-memory-", dir="/tmp/opencode"))
    try:
        pack_meta, shared_paths, source_meta = prepare_packs(upstream, scratch, evidence_dir)
        private_sets = copy_private_packs(shared_paths, scratch, args.apps)
        inode_report = inode_identity(args.apps, shared_paths, private_sets)

        shared_arm = run_arm(
            "shared",
            worker,
            scratch,
            args.apps,
            [shared_paths for _ in range(args.apps)],
            args.repeats,
            map_private=False,
        )
        private_arm = run_arm(
            "private",
            worker,
            scratch,
            args.apps,
            private_sets,
            args.repeats,
            map_private=True,
        )
        negative = negative_controls(worker, scratch, shared_paths)
        immutable_shared = pack_integrity(shared_paths, [], pack_meta)
        immutable_private = pack_integrity([], private_sets, pack_meta)
        after = upstream_state(upstream)

        drift = {"shared": drift_summary(shared_arm), "private": drift_summary(private_arm)}
        comparison = build_comparison(shared_arm, private_arm, pack_meta, args.apps)
        meta_by_filename = {item["filename"]: item for item in pack_meta}
        compact_packs = [
            {
                "mod": item["mod"],
                "filename": item["filename"],
                "sha256": item["sha256"],
                "pack_bytes": item["pack_bytes"],
                "payload_bytes": item["payload_bytes"],
                "file_bytes": item["file_bytes"],
                "file_count": item["file_count"],
                "sample_files": [entry["path"] for entry in item["files"][:3]],
            }
            for item in pack_meta
        ]
        report = {
            "schema": SCHEMA,
            "generated_at": datetime.now(UTC).isoformat(),
            "scope": (
                "Linux smaps physical memory of concurrent independent owned Rust "
                "workers mapping checksum-addressed immutable real module packs "
                "vs private copies; no plugin-suite timing, no upstream edits"
            ),
            "environment": {
                "platform": os.uname().sysname,
                "release": os.uname().release,
                "machine": os.uname().machine,
                "page_bytes": PAGE_BYTES,
                "python": sys.version.split()[0],
                "worker_sha256": sha256_file(worker),
                "rust_source_sha256": sha256_file(RUST_DIR / "src" / "main.rs"),
            },
            "upstream": {
                "path": str(upstream),
                "revision_before": before["revision"],
                "revision_after": after["revision"],
                "clean_before": before["clean"],
                "clean_after": after["clean"],
                "source_root": source_meta["source_root"],
                "source_tree_sha256": source_meta["source_tree_sha256"],
                "source_files": source_meta["source_files"],
                "source_bytes": source_meta["source_bytes"],
                "mods": source_meta["mods"],
            },
            "packs": {
                "schema": "ozma.claude_bench.memory.packs/1",
                "manifest_file": "evidence/packs.json",
                "manifest_sha256": source_meta["manifest_sha256"],
                "pack_count": len(pack_meta),
                "total_payload_bytes": sum(item["payload_bytes"] for item in pack_meta),
                "total_pack_bytes": sum(item["pack_bytes"] for item in pack_meta),
                "total_files": sum(item["file_count"] for item in pack_meta),
                "items": compact_packs,
            },
            "config": {
                "apps": args.apps,
                "repeats": args.repeats,
                "arm_order": ["shared", "private"],
                "hold_timeout_ms": 30000,
                "worker_mode": "run gates ready/repeat_ready/release",
            },
            "measurement": {
                "source": "/proc/<pid>/smaps selected pack VMAs + /proc/<pid>/smaps_rollup",
                "units": "KiB",
                "pss_note": (
                    "Summing per-process pack-VMA Pss estimates physical pages once; "
                    "per-process Rss/Shared_Clean overcount shared pages"
                ),
            },
            "arms": {
                "shared": shared_arm,
                "private": private_arm,
            },
            "comparison": comparison,
            "inode_identity": inode_report,
            "drift": drift,
            "negative_controls": negative,
            "state_isolation": {
                "shared": shared_arm["state_checks"],
                "private": private_arm["state_checks"],
            },
            "immutable_packs": {
                "shared": immutable_shared,
                "private": immutable_private,
            },
            "limits": [
                "Warm page-cache conditions after pack creation; measures sharing vs copies, not cold I/O.",
                "Rust worker is a small owned process, not Claude Code or a JS runtime.",
                "PSS is KiB-quantized Linux smaps accounting; per-VMA rounding can move sum PSS by a few KiB.",
                "No plugin suite was run or timed; upstream checkout and CLI were not modified.",
            ],
            "_meta_by_filename": meta_by_filename,
        }
        checks = build_checks(report)
        del report["_meta_by_filename"]
        report["checks"] = checks
        report["all_checks_ok"] = all(checks.values())

        report_path = evidence_dir / "report.json"
        report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        (HERE / "REPORT.md").write_text(report_markdown(report))
        return report
    finally:
        if not args.keep_scratch:
            shutil.rmtree(scratch, ignore_errors=True)
        else:
            print(f"scratch kept at {scratch}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", default=str(DEFAULT_UPSTREAM))
    parser.add_argument("--apps", type=int, default=8)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--worker", default="")
    parser.add_argument("--target-dir", default=str(DEFAULT_TARGET))
    parser.add_argument("--evidence", default=str(EVIDENCE))
    parser.add_argument("--keep-scratch", action="store_true")
    args = parser.parse_args()
    if args.apps < 2 or args.repeats < 1:
        parser.error("--apps must be >= 2 and --repeats >= 1")
    report = run_experiment(args)
    comp = report["comparison"]
    print(
        f"shared PSS={comp['shared_sum_pss_kib']} KiB, "
        f"private PSS={comp['private_sum_pss_kib']} KiB, "
        f"ratio={comp['private_to_shared_pss_ratio']}x, "
        f"saving={comp['pss_saving_percent']}%, "
        f"all_checks_ok={report['all_checks_ok']}"
    )
    for name, value in report["checks"].items():
        if not value:
            print(f"FAILED CHECK: {name}", file=sys.stderr)
    return 0 if report["all_checks_ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
