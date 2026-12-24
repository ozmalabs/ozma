#!/usr/bin/env python3
"""Style/toolchain lint and evidence invariant validation for the memory experiment."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUST = HERE / "rust"
EVIDENCE = HERE / "evidence"
UPSTREAM = Path("/tmp/opencode/claude-code-bench")
DEFAULT_TARGET = Path("/tmp/opencode/claude-bench-memory-target")
SCHEMA = "ozma.claude_bench.memory.experiment/1"
REPORT_SCHEMA = "ozma.claude_bench.memory.lint/1"


def sha256_file(path: Path) -> str:
    import hashlib

    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def truncate(text: str, limit: int = 4000) -> str:
    return text if len(text) <= limit else text[:limit] + "\n...[truncated]"


def run_command(
    name: str,
    command: list[str],
    *,
    cwd: Path | None = None,
    env: dict | None = None,
    timeout: int = 300,
) -> dict:
    try:
        proc = subprocess.run(
            command,
            cwd=cwd,
            env=env,
            capture_output=True,
            text=True,
            check=False,
            timeout=timeout,
        )
        return {
            "name": name,
            "kind": "command",
            "command": " ".join(str(part) for part in command),
            "returncode": proc.returncode,
            "ok": proc.returncode == 0,
            "stdout": truncate(proc.stdout),
            "stderr": truncate(proc.stderr),
        }
    except subprocess.TimeoutExpired as exc:
        return {
            "name": name,
            "kind": "command",
            "command": " ".join(str(part) for part in command),
            "returncode": None,
            "ok": False,
            "stdout": truncate(exc.stdout or ""),
            "stderr": f"timed out after {timeout}s",
        }


def add_evidence(checks: list[dict], name: str, condition: bool, detail=None) -> None:
    checks.append({"name": name, "kind": "evidence", "ok": bool(condition), "detail": detail})


def validate_evidence() -> list[dict]:
    checks: list[dict] = []
    report_path = EVIDENCE / "report.json"
    manifest_path = EVIDENCE / "packs.json"
    report_md_path = HERE / "REPORT.md"
    add_evidence(checks, "report_exists", report_path.is_file(), str(report_path))
    add_evidence(checks, "manifest_exists", manifest_path.is_file(), str(manifest_path))
    add_evidence(checks, "report_markdown_exists", report_md_path.is_file(), str(report_md_path))
    if not (report_path.is_file() and manifest_path.is_file() and report_md_path.is_file()):
        return checks

    report = json.loads(report_path.read_text())
    manifest = json.loads(manifest_path.read_text())
    report_md = report_md_path.read_text()

    add_evidence(checks, "report_schema", report.get("schema") == SCHEMA, report.get("schema"))
    add_evidence(
        checks,
        "report_all_checks_true",
        report.get("all_checks_ok") is True
        and bool(report.get("checks"))
        and all(report["checks"].values()),
        report.get("checks"),
    )
    expected_checks = {
        "upstream_unmodified",
        "concurrent_apps_mapped_packs",
        "checksums_verified_from_mmap",
        "repeated_loading_verified",
        "shared_pss_near_one_copy",
        "private_pss_near_n_copies",
        "sharing_reduces_physical_memory",
        "inodes_isolate_private_copies",
        "drift_bounded_both_arms",
        "negative_controls_rejected",
        "isolated_mutable_state",
        "packs_immutable_and_unchanged",
    }
    add_evidence(
        checks,
        "report_checks_expected",
        set(report.get("checks", {})) == expected_checks,
        sorted(report.get("checks", {})),
    )
    add_evidence(
        checks,
        "report_no_internal_meta",
        "_meta_by_filename" not in report,
        "_meta_by_filename" in report,
    )

    git_head = subprocess.run(
        ["git", "-C", str(UPSTREAM), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    git_status = subprocess.run(
        ["git", "-C", str(UPSTREAM), "status", "--porcelain"],
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    upstream = report["upstream"]
    add_evidence(
        checks,
        "upstream_clean_and_pinned",
        git_head.returncode == 0
        and git_head.stdout.strip() == upstream["revision_before"] == upstream["revision_after"]
        and git_status.returncode == 0
        and git_status.stdout.strip() == ""
        and upstream["clean_before"] is True
        and upstream["clean_after"] is True,
        {
            "revision": git_head.stdout.strip(),
            "status": git_status.stdout.strip(),
            "reported": upstream["revision_before"],
        },
    )

    add_evidence(
        checks,
        "manifest_sha_matches_report",
        sha256_file(manifest_path) == report["packs"]["manifest_sha256"],
        sha256_file(manifest_path),
    )
    add_evidence(
        checks,
        "manifest_pack_totals",
        len(manifest["packs"]) == report["packs"]["pack_count"]
        and sum(item["file_count"] for item in manifest["packs"]) == report["packs"]["total_files"]
        and sum(item["payload_bytes"] for item in manifest["packs"])
        == report["packs"]["total_payload_bytes"],
        {
            "packs": len(manifest["packs"]),
            "files": report["packs"]["total_files"],
            "payload_bytes": report["packs"]["total_payload_bytes"],
        },
    )
    add_evidence(
        checks,
        "manifest_pack_sources_real",
        all(
            all(item["path"].startswith("mods/") for item in pack["files"])
            and pack["file_count"] == len(pack["files"])
            and pack["pack_bytes"] > pack["payload_bytes"] > 0
            for pack in manifest["packs"]
        ),
        [pack["mod"] for pack in manifest["packs"]],
    )

    comp = report["comparison"]
    apps = report["config"]["apps"]
    add_evidence(
        checks,
        "shared_private_pss_result",
        apps >= 2
        and comp["shared_sum_pss_kib"] < comp["private_sum_pss_kib"]
        and comp["private_to_shared_pss_ratio"] >= 0.75 * apps
        and comp["pss_saving_kib"] > 0
        and comp["expected_private_sum_pss_kib"]
        == comp["expected_shared_sum_pss_kib"] * apps,
        {
            "shared_pss_kib": comp["shared_sum_pss_kib"],
            "private_pss_kib": comp["private_sum_pss_kib"],
            "ratio": comp["private_to_shared_pss_ratio"],
            "saving_percent": comp["pss_saving_percent"],
        },
    )
    add_evidence(
        checks,
        "per_app_vmas_and_verification",
        all(
            len(arm["apps"]) == apps
            and all(
                app["pid_matches"]
                and app["repeat_verify_ok"]
                and len(app["repeat_ms"]) == report["config"]["repeats"]
                and app["state_counter"] == report["config"]["repeats"] + 2
                and len(app["packs"]) == report["packs"]["pack_count"]
                and all(pack["immutable"] and pack["write_blocked"] for pack in app["packs"])
                for app in arm["apps"]
            )
            and all(
                row["alive"] and row["vma_count"] == row["expected_pack_count"]
                for row in arm["snapshots"]["startup"]["apps"]
            )
            for arm in (report["arms"]["shared"], report["arms"]["private"])
        ),
        {
            "shared_apps": len(report["arms"]["shared"]["apps"]),
            "private_apps": len(report["arms"]["private"]["apps"]),
        },
    )

    drift = report["drift"]
    add_evidence(
        checks,
        "drift_bounded",
        all(
            drift[arm]["ok"] is True
            and drift[arm]["vma_counts_stable"] is True
            and drift[arm]["sizes_stable"] is True
            and abs(drift[arm]["delta_kib"]["pss_kib"]) <= drift[arm]["tolerance_kib"]
            for arm in ("shared", "private")
        ),
        {arm: drift[arm]["delta_kib"]["pss_kib"] for arm in ("shared", "private")},
    )
    negative = report["negative_controls"]
    add_evidence(
        checks,
        "negative_controls_rejected",
        negative["baseline_valid_verify"]["ok"] is True
        and negative["all_rejected"] is True
        and negative["immutable_write_probe"]["write_blocked"] is True
        and len(negative["controls"]) == 5
        and all(item["rejected"] and item["returncode"] != 0 for item in negative["controls"]),
        [
            {"name": item["name"], "returncode": item["returncode"]}
            for item in negative["controls"]
        ],
    )
    add_evidence(
        checks,
        "state_isolation",
        report["state_isolation"]["shared"]["all_ok"] is True
        and report["state_isolation"]["private"]["all_ok"] is True
        and all(
            row["ok"] and row["checks"]["app_id_matches"] and row["checks"]["only_state_file"]
            for arm in ("shared", "private")
            for row in report["state_isolation"][arm]["apps"]
        ),
        {
            arm: len(report["state_isolation"][arm]["apps"])
            for arm in ("shared", "private")
        },
    )
    inode = report["inode_identity"]
    add_evidence(
        checks,
        "private_inodes_isolated",
        inode["ok"] is True
        and inode["all_private_distinct_inodes"] is True
        and inode["private_disjoint_from_shared"] is True
        and inode["all_content_matches_address"] is True
        and inode["private_unique_inode_count"] == apps * report["packs"]["pack_count"],
        {
            "private_copy_count": inode["private_copy_count"],
            "unique": inode["private_unique_inode_count"],
        },
    )
    add_evidence(
        checks,
        "immutable_packs_unchanged",
        report["immutable_packs"]["shared"]["all_ok"] is True
        and report["immutable_packs"]["private"]["all_ok"] is True
        and report["immutable_packs"]["shared"]["checked_files"]
        == report["packs"]["pack_count"]
        and report["immutable_packs"]["private"]["checked_files"]
        == apps * report["packs"]["pack_count"],
        {
            "shared": report["immutable_packs"]["shared"]["checked_files"],
            "private": report["immutable_packs"]["private"]["checked_files"],
        },
    )
    add_evidence(
        checks,
        "report_markdown_matches_result",
        "Startup memory result" in report_md
        and "Negative drift/tamper controls" in report_md
        and str(comp["shared_sum_pss_kib"]) in report_md
        and str(comp["private_sum_pss_kib"]) in report_md
        and "All checks" in report_md,
        {
            "shared_pss_kib": comp["shared_sum_pss_kib"],
            "private_pss_kib": comp["private_sum_pss_kib"],
        },
    )
    return checks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", default=str(DEFAULT_TARGET))
    args = parser.parse_args()
    target_dir = Path(args.target_dir)
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env.setdefault("PYTHONDONTWRITEBYTECODE", "1")

    checks: list[dict] = []
    for path in sorted(HERE.glob("*.py")) + sorted((HERE / "tests").glob("*.py")):
        checks.append(
            run_command(
                f"py_compile_{path.name}",
                [sys.executable, "-m", "py_compile", str(path)],
                env=env,
            )
        )

    ruff = shutil.which("ruff")
    if ruff:
        checks.append(run_command("ruff_check", [ruff, "check", str(HERE)], env=env))
    else:
        checks.append(
            {
                "name": "ruff_check",
                "kind": "command",
                "command": "ruff check .",
                "returncode": None,
                "ok": True,
                "skipped": True,
                "stdout": "",
                "stderr": "ruff is not installed; skipped",
            }
        )

    checks.append(run_command("cargo_fmt_check", ["cargo", "fmt", "--check"], cwd=RUST, env=env))
    checks.append(
        run_command(
            "cargo_clippy",
            ["cargo", "clippy", "--offline", "--all-targets", "--", "-D", "warnings"],
            cwd=RUST,
            env=env,
        )
    )
    checks.append(
        run_command(
            "cargo_test",
            ["cargo", "test", "--offline", "--locked"],
            cwd=RUST,
            env=env,
        )
    )
    checks.append(
        run_command(
            "python_unittest",
            [sys.executable, "-m", "unittest", "discover", "-s", "tests", "-v"],
            cwd=HERE,
            env=env,
        )
    )
    checks.extend(validate_evidence())

    all_ok = all(item["ok"] for item in checks)
    hashes = {
        "report.json": sha256_file(EVIDENCE / "report.json")
        if (EVIDENCE / "report.json").is_file()
        else None,
        "packs.json": sha256_file(EVIDENCE / "packs.json")
        if (EVIDENCE / "packs.json").is_file()
        else None,
        "REPORT.md": sha256_file(HERE / "REPORT.md") if (HERE / "REPORT.md").is_file() else None,
        "README.md": sha256_file(HERE / "README.md"),
        "run.py": sha256_file(HERE / "run.py"),
        "rust/src/main.rs": sha256_file(RUST / "src" / "main.rs"),
    }
    result = {
        "schema": REPORT_SCHEMA,
        "generated_at": datetime.now(UTC).isoformat(),
        "all_ok": all_ok,
        "passed": sum(1 for item in checks if item["ok"]),
        "total": len(checks),
        "checks": checks,
        "hashes": hashes,
    }
    (EVIDENCE / "lint.json").write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    for item in checks:
        status = "ok" if item["ok"] else "FAIL"
        print(f"{status}: {item['name']}")
    print(f"lint {'passed' if all_ok else 'FAILED'}: {result['passed']}/{result['total']}")
    return 0 if all_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
