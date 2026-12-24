#!/usr/bin/env python3
"""Style/toolchain lint, JS integration runs, and report invariant validation."""

from __future__ import annotations

import hashlib
import json
import os
import resource
import shutil
import statistics
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPORT = HERE / "report.json"
NATIVE = HERE / "Cargo.toml"
LINT_TARGET = Path("/tmp/opencode/claude-bench-shared-private-lint-target")
LINT_BUILD = Path("/tmp/opencode/claude-bench-shared-private-lint-build")
BUN = Path("/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun")
SCHEMA = "ozma.claude_bench.acquire.shared_private/1"
SEED = b"ozma-claude-bench-acquire-shared-private-resource-v1"
SIZE = 16 * 1024 * 1024
MAGIC = b"OZMA-RESOURCE-V1\n"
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


def truncate(text: str, limit: int = 4000) -> str:
    return text if len(text) <= limit else text[:limit] + "\n...[truncated]"


def run_check(
    name: str,
    command: list[str],
    *,
    env: dict | None = None,
    cwd: Path | None = None,
    timeout: int = 300,
) -> dict:
    proc = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
        preexec_fn=no_core,
    )
    return {
        "name": name,
        "command": " ".join(str(part) for part in command),
        "returncode": proc.returncode,
        "ok": proc.returncode == 0,
        "stdout": truncate(proc.stdout),
        "stderr": truncate(proc.stderr),
    }


def build_lint_addon() -> tuple[Path | None, dict]:
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(LINT_TARGET)
    result = run_check(
        "cargo_build_release",
        [
            "cargo",
            "build",
            "--release",
            "--offline",
            "--manifest-path",
            str(NATIVE),
        ],
        env=env,
        cwd=HERE,
    )
    if not result["ok"]:
        return None, result
    so = LINT_TARGET / "release" / "libshared_private_napi.so"
    LINT_BUILD.mkdir(parents=True, exist_ok=True)
    addon = LINT_BUILD / "addon.node"
    shutil.copy2(so, addon)
    return addon, result


def run_integration_check(runtime: str, runtime_path: str, addon: Path) -> tuple[dict, dict]:
    proc = subprocess.run(
        [
            runtime_path,
            str(HERE / "tests" / "integration.mjs"),
            "--addon",
            str(addon),
        ],
        cwd=HERE,
        capture_output=True,
        text=True,
        check=False,
        timeout=240,
        preexec_fn=no_core,
    )
    parsed = None
    error = None
    try:
        parsed = json.loads(proc.stdout.strip().splitlines()[-1])
    except Exception as exc:  # noqa: BLE001
        error = f"could not parse integration JSON: {exc}"
    ok = (
        proc.returncode == 0
        and parsed is not None
        and parsed.get("ok") is True
        and parsed.get("failed") == 0
    )
    detail = {
        "name": f"integration_{runtime}",
        "command": f"{runtime_path} {HERE / 'tests' / 'integration.mjs'} --addon {addon}",
        "returncode": proc.returncode,
        "ok": ok,
        "checks": parsed.get("checks") if parsed else None,
        "runtime": parsed.get("runtime") if parsed else None,
        "error": error or (parsed.get("error") if parsed else None),
        "stdout": truncate(proc.stdout, 1000),
        "stderr": truncate(proc.stderr, 2000),
    }
    return detail, parsed or {}


def validate_evidence() -> tuple[list[dict], dict]:
    checks: list[dict] = []

    def check(name: str, condition: bool, detail=None) -> None:
        checks.append({"name": name, "ok": bool(condition), "detail": detail})

    if not REPORT.is_file():
        check("report_exists", False, str(REPORT))
        return checks, {"report_sha256": None}
    report = json.loads(REPORT.read_text())
    check("report_schema", report.get("schema") == SCHEMA, report.get("schema"))
    check("report_all_ok", report.get("all_ok") is True, report.get("all_ok"))
    check(
        "report_checks_all_ok",
        all(item["ok"] for item in report.get("checks", [])),
        [item["name"] for item in report.get("checks", []) if not item["ok"]],
    )

    resource_info = report["resource"]
    expected_sha = hashlib.sha256(
        MAGIC + hashlib.shake_256(SEED).digest(SIZE - len(MAGIC))
    ).hexdigest()
    check("resource_size", resource_info["size_bytes"] == SIZE == 16 * 1024 * 1024,
          resource_info["size_bytes"])
    check("resource_deterministic_sha", resource_info["sha256"] == expected_sha,
          resource_info["sha256"])
    check("resource_mode_0444", resource_info["mode"] == "0444", resource_info["mode"])
    check(
        "resource_private_inodes_distinct",
        resource_info.get("private_inodes_distinct") is True
        and len(set(resource_info.get("private_inodes", []))) == 8
        and resource_info["shared_inode"] not in set(resource_info.get("private_inodes", [])),
        resource_info.get("private_inodes"),
    )
    check(
        "resource_copies_identical",
        report["cleanup"]["resources_unchanged"] is True
        and resource_info.get("sha256_shared") == expected_sha
        and all(value == expected_sha for value in resource_info.get("sha256_private", [])),
    )

    conditions = report.get("conditions", [])
    keys = {(item["runtime"], item["concurrency"], item["arm"]) for item in conditions}
    expected_keys = {
        (runtime, concurrency, arm)
        for runtime in RUNTIMES
        for concurrency in CONCURRENCIES
        for arm in ARMS
    }
    check("conditions_12_present", keys == expected_keys and len(conditions) == 12, sorted(keys))
    by_key = {
        (item["runtime"], item["concurrency"], item["arm"]): item
        for item in conditions
    }
    raw_sample_count = 0
    for key in sorted(expected_keys):
        item = by_key.get(key)
        if item is None:
            continue
        label = f"{key[0]}_c{key[1]}_{key[2]}"
        workers = item.get("workers", [])
        cond_ok = (
            item.get("checks_ok") is True
            and all(check_item["ok"] for check_item in item.get("checks", []))
            and len(workers) == key[1]
            and all(worker.get("checks_ok") is True for worker in workers)
            and all(
                check_item["ok"]
                for worker in workers
                for check_item in worker.get("checks", [])
            )
        )
        check(f"condition_{label}_workers_ok", cond_ok)
        inodes = [worker["ready"]["info"]["inode"] for worker in workers]
        if key[2] == "shared":
            inode_ok = len(set(inodes)) == 1 and inodes[0] == resource_info["shared_inode"]
        else:
            inode_ok = (
                len(set(inodes)) == key[1]
                and resource_info["shared_inode"] not in set(inodes)
                and set(inodes).issubset(set(resource_info["private_inodes"]))
            )
        check(f"condition_{label}_inodes", inode_ok, inodes)
        sample_ok = True
        median_values = []
        for worker in workers:
            samples = worker.get("samples", [])
            raw_sample_count += len(samples)
            phases = [sample["phase"] for sample in samples]
            if phases != ["startup", "after_recheck"]:
                sample_ok = False
            for sample in samples:
                mapping = sample["mapping"]
                process = sample["process"]
                if not (
                    mapping["vmas"] >= 1
                    and mapping["size_kib"] == SIZE // 1024
                    and mapping["perms"] == ["r--s"]
                    and mapping["rss_kib"] >= int(0.9 * SIZE // 1024)
                    and mapping["pss_kib"] > 0
                    and "pss_anon_kib" in process
                    and process["pss_anon_kib"] > 0
                    and process["rss_kib"] > mapping["rss_kib"]
                ):
                    sample_ok = False
            median_values.append(worker["summary"])
        check(f"condition_{label}_raw_samples", sample_ok and len(median_values) == key[1])
        expected_medians = {
            metric: round(
                float(statistics.median(item[metric] for item in median_values)), 3
            )
            for metric in METRICS
        }
        check(
            f"condition_{label}_medians_match_raw",
            item["medians"] == expected_medians,
            {"report": item["medians"], "recomputed": expected_medians},
        )
        mutation_ok = True
        for worker in workers:
            ready = worker["ready"]
            index = worker["index"]
            recheck = worker["recheck"]
            exit_msg = worker["exit"]
            marker = 100 + index
            if not (
                ready["mutated"]["counter"] == 5
                and ready["mutated"]["marker"] == marker
                and ready["mutated"]["mutations"] == 3
                and ready["guard_after_mutation"]["counter"] == 0
                and ready["reset"]["counter"] == 0
                and ready["guard_after_reset"]["counter"] == 7
                and ready["after_reset_bump"]["counter"] == 5
                and ready["js_state"]["counter"] == 5
                and ready["js_state"]["marker"] == marker
                and ready["js_state"]["history"] == [3, 5]
                and ready["isolation_ok"] is True
                and recheck["snapshot"]["counter"] == 6
                and recheck["snapshot"]["mutations"] == 2
                and recheck["guard_snapshot"]["counter"] == 7
                and recheck["js_state"]["counter"] == 6
                and recheck["js_state"]["history"] == [3, 5, 6]
                and exit_msg["resource_closed"] is True
                and exit_msg["session_closed"] is True
                and exit_msg["guard_closed"] is True
                and exit_msg["js_state"]["counter"] == 6
                and worker["returncode"] == 0
            ):
                mutation_ok = False
        check(f"condition_{label}_private_state_mutations", mutation_ok)
        check(
            f"condition_{label}_held_concurrently",
            len(set(item["pids"])) == key[1]
            and item["held_overlap_seconds"] > 0,
            item["held_overlap_seconds"],
        )
    check("raw_samples_expected_count", raw_sample_count == 104, raw_sample_count)

    sharing_ok = True
    sharing_detail = {}
    for runtime in RUNTIMES:
        for concurrency in CONCURRENCIES:
            item = report.get("sharing", {}).get(runtime, {}).get(str(concurrency))
            if not item:
                sharing_ok = False
                continue
            shared_sum = item["shared_sum_mapping_pss_kib"]
            private_sum = item["private_sum_mapping_pss_kib"]
            ratio = item["ratio_private_over_shared"]
            target = SIZE // 1024
            ok = (
                abs(ratio - concurrency) <= 0.05 * concurrency
                and 0.85 * target <= shared_sum <= 1.15 * target
                and 0.85 * target * concurrency <= private_sum <= 1.15 * target * concurrency
                and item["shared_sum_mapping_rss_kib"] == target * concurrency
                and item["private_sum_mapping_rss_kib"] == target * concurrency
            )
            if not ok:
                sharing_ok = False
            sharing_detail[f"{runtime}_c{concurrency}"] = {
                "ratio": ratio,
                "shared_sum_mapping_pss_kib": shared_sum,
                "private_sum_mapping_pss_kib": private_sum,
            }
    check("sharing_pss_ratios_match_n", sharing_ok, sharing_detail)

    for runtime in RUNTIMES:
        integration = report.get("integration", {}).get(runtime, {})
        check(
            f"integration_report_{runtime}",
            integration.get("ok") is True
            and (integration.get("checks") or 0) >= 80,
            {"ok": integration.get("ok"), "checks": integration.get("checks")},
        )
        negative = report.get("negative_controls", {}).get(runtime, {})
        required = [
            "wrong_expected_digest_rejected",
            "corrupt_content_rejected",
            "truncated_resource_rejected",
            "bad_magic_rejected",
            "writable_resource_rejected",
            "runtime_drift_rejected",
            "immutable_file_open_write_denied",
            "readonly_map_write_denied_sigsegv",
            "borrow_over_max_rejected",
            "read_over_max_rejected",
            "borrow_out_of_bounds_rejected",
            "session_wrong_type_rejected",
            "resource_wrong_type_rejected",
        ]
        rejected = negative.get("rejected", {})
        check(
            f"negative_controls_{runtime}",
            negative.get("all_rejected") is True
            and all(rejected.get(name) is True for name in required),
            {name: rejected.get(name) for name in required},
        )

    cleanup = report.get("cleanup", {})
    check(
        "parent_cleanup",
        cleanup.get("condition_pids_gone") is True
        and cleanup.get("lingering_condition_pids") == []
        and cleanup.get("lingering_worker_pids") == []
        and cleanup.get("resources_unchanged") is True
        and cleanup.get("abort_probe_ok") is True
        and cleanup.get("scratch_removed") is True
        and cleanup.get("scratch_exists") is False,
        cleanup,
    )
    check(
        "abort_probes",
        all(item.get("ok") is True and item.get("proc_entry_gone") is True
            for item in report.get("abort_probe", {}).values()),
        report.get("abort_probe"),
    )
    perms_ok = all(
        sample["mapping"]["perms"] == ["r--s"]
        for item in conditions
        for worker in item.get("workers", [])
        for sample in worker.get("samples", [])
    )
    check(
        "read_only_vma_perms_all_samples",
        perms_ok,
        {"conditions": len(conditions), "raw_samples": raw_sample_count},
    )
    return checks, {
        "report_sha256": hashlib.sha256(REPORT.read_bytes()).hexdigest(),
        "raw_samples": raw_sample_count,
        "conditions": len(conditions),
    }


def main() -> int:
    checks: list[dict] = []
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(LINT_TARGET)

    python_files = sorted(HERE.glob("*.py"))
    js_files = sorted(HERE.glob("*.mjs")) + sorted((HERE / "tests").glob("*.mjs"))
    for path in python_files:
        checks.append(
            run_check(
                f"py_compile_{path.name}",
                [sys.executable, "-m", "py_compile", str(path)],
            )
        )
    ruff_candidates = [
        Path.cwd() / "ozagia" / ".venv" / "bin" / "ruff",
    ]
    ruff = next((path for path in ruff_candidates if path.is_file()), None)
    ruff_cmd = str(ruff) if ruff is not None else shutil.which("ruff")
    if ruff_cmd:
        checks.append(
            run_check("ruff", [ruff_cmd, "check", *[str(path) for path in python_files]])
        )
    else:
        checks.append({"name": "ruff", "ok": False, "detail": "ruff not found"})
    node = shutil.which("node") or "node"
    for path in js_files:
        checks.append(run_check(f"node_check_{path.name}", [node, "--check", str(path)]))
    checks.append(
        run_check(
            "cargo_fmt_check",
            ["cargo", "fmt", "--manifest-path", str(NATIVE), "--", "--check"],
            env=env,
        )
    )
    checks.append(
        run_check(
            "cargo_clippy",
            [
                "cargo",
                "clippy",
                "--offline",
                "--manifest-path",
                str(NATIVE),
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
            env=env,
        )
    )
    checks.append(
        run_check(
            "cargo_test",
            ["cargo", "test", "--offline", "--manifest-path", str(NATIVE)],
            env=env,
        )
    )
    addon, build_result = build_lint_addon()
    checks.append(build_result)
    if addon is not None:
        for runtime, runtime_path in (("node", node), ("bun", str(BUN))):
            detail, _ = run_integration_check(runtime, runtime_path, addon)
            checks.append(detail)

    evidence_checks, evidence_info = validate_evidence()
    all_ok = all(item["ok"] for item in checks) and all(
        item["ok"] for item in evidence_checks
    )
    result = {
        "schema": "ozma.claude_bench.acquire.shared_private.lint/1",
        "created_at": datetime.now(UTC).isoformat(),
        "all_ok": all_ok,
        "tool_checks": checks,
        "evidence_checks": evidence_checks,
        "evidence": evidence_info,
    }
    out = HERE / "lint.json"
    out.write_text(json.dumps(result, indent=2) + "\n")
    print(
        json.dumps(
            {
                "all_ok": all_ok,
                "tool_failures": [item["name"] for item in checks if not item["ok"]],
                "evidence_failures": [
                    item["name"] for item in evidence_checks if not item["ok"]
                ],
                "output": str(out),
            },
            indent=2,
        )
    )
    return 0 if all_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
