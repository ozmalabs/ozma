#!/usr/bin/env python3
"""Run style/toolchain lint and validate resident/evidence invariants."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
EVIDENCE = HERE / "evidence"
NATIVE = HERE / "native" / "Cargo.toml"
LINT_TARGET = Path("/tmp/opencode/claude-bench-resident-lint-target")
KERNEL_DIGEST = "2910981361c6774c2c0c7ca56cb37c8d35b574d1a7c3b28069e85a3c68a9f248"
UPSTREAM_DIGEST = "2911afe93f402968503a12f4316323d8b21a64547ae832953b94257fff067bdb"


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def truncate(text: str, limit: int = 4000) -> str:
    return text if len(text) <= limit else text[:limit] + "\n...[truncated]"


def run_check(name: str, command: list[str], env: dict | None = None,
              cwd: Path | None = None) -> dict:
    proc = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=180,
    )
    return {
        "name": name,
        "command": " ".join(str(part) for part in command),
        "returncode": proc.returncode,
        "ok": proc.returncode == 0,
        "stdout": truncate(proc.stdout),
        "stderr": truncate(proc.stderr),
    }


def validate_evidence() -> tuple[list[dict], dict]:
    checks: list[dict] = []

    def check(name: str, condition: bool, detail=None) -> None:
        checks.append({"name": name, "ok": bool(condition), "detail": detail})

    report = json.loads((EVIDENCE / "report.json").read_text())
    parity = {
        runtime: json.loads((EVIDENCE / f"parity-{runtime}.json").read_text())
        for runtime in ("node", "bun")
    }
    microbench = {
        runtime: json.loads((EVIDENCE / f"microbench-{runtime}.json").read_text())
        for runtime in ("node", "bun")
    }
    reference = json.loads((EVIDENCE / "reference.json").read_text())

    check("report_schema", report.get("schema") == "ozma.claude_bench.resident.experiment/1",
          report.get("schema"))
    check("upstream_source_digest",
          report["environment"]["upstream_source_sha256"] == UPSTREAM_DIGEST,
          report["environment"]["upstream_source_sha256"])
    kernel_generated = HERE.parent / "kernel" / "rust" / "src" / "generated.rs"
    check("kernel_generated_unchanged",
          kernel_generated.is_file() and sha256_file(kernel_generated) == KERNEL_DIGEST,
          sha256_file(kernel_generated) if kernel_generated.is_file() else None)
    check("saved_matches_kernel_digest",
          report["workloads"]["saved"]["matches_kernel_recorded_digest"] is True and
          report["workloads"]["saved"]["output_digest"] ==
          "99cdcb303b5d461928380d76d8970a36050b974c2f6ff3dfef0637878b5fc132",
          report["workloads"]["saved"]["output_digest"])

    for runtime in ("node", "bun"):
        item = parity[runtime]
        counts = item["counts"]
        check(f"parity_{runtime}_ok", item["parity_ok"] is True and not item["mismatches"],
              item["mismatches"])
        check(f"parity_{runtime}_addon_supported", item["addon_supported"] is True,
              item["addon_error"])
        check(f"parity_{runtime}_owned_matches",
              counts["owned_matches"] == counts["normal"],
              {"owned": counts["owned_matches"], "normal": counts["normal"]})
        expected_borrowed = counts["normal"] - counts["surrogate_cases"]
        check(f"parity_{runtime}_native_string_matches",
              counts["native_string_matches"] == expected_borrowed,
              {"matches": counts["native_string_matches"], "expected": expected_borrowed})
        check(f"parity_{runtime}_native_borrowed_matches",
              counts["native_borrowed_matches"] == counts["native_borrowed_cases"] ==
              expected_borrowed,
              {"matches": counts["native_borrowed_matches"],
               "cases": counts["native_borrowed_cases"]})
        check(f"parity_{runtime}_native_shared_matches",
              counts["native_shared_matches"] == counts["native_shared_cases"] ==
              expected_borrowed,
              {"matches": counts["native_shared_matches"],
               "cases": counts["native_shared_cases"]})
        check(f"parity_{runtime}_surrogates",
              counts["surrogate_owned_matches"] == counts["surrogate_cases"] ==
              counts["surrogate_native_rejected"],
              {key: counts[key] for key in (
                  "surrogate_cases", "surrogate_owned_matches",
                  "surrogate_native_rejected")})
        check(f"parity_{runtime}_invalid_domains",
              counts["invalid_cells_owned_matches"] == counts["special"] and
              counts["invalid_cells_native_rejected"] ==
              counts["invalid_cells_native_cases"] and
              counts["invalid_utf8_rejected"] is True and
              counts["invalid_utf8_shared_rejected"] is True and
              counts["short_output_rejected"] is True,
              {key: counts[key] for key in (
                  "special", "invalid_cells_owned_matches",
                  "invalid_cells_native_rejected", "invalid_utf8_rejected",
                  "invalid_utf8_shared_rejected", "short_output_rejected")})
        for workload_name in ("saved", "unseen"):
            expected_digest = report["workloads"][workload_name]["output_digest"]
            digests = item["workload_digests"][workload_name]
            check(f"parity_{runtime}_{workload_name}_digests",
                  digests["upstream"] == expected_digest and
                  digests["owned"] == expected_digest and
                  digests["native_string"] == expected_digest and
                  digests["native_shared"] == expected_digest and
                  digests["shared_matches"] is True,
                  digests)

    for key in ("bun_raw_ts_saved", "node_esbuild_bundle_saved",
                "bun_raw_ts_unseen", "node_esbuild_bundle_unseen"):
        reference_item = reference[key]
        workload_name = "saved" if key.endswith("_saved") else "unseen"
        check(f"reference_{key}_digest",
              reference_item["digest"] ==
              report["workloads"][workload_name]["output_digest"],
              reference_item["digest"])
    check("reference_bun_ts_vs_node_bundle_saved",
          reference["bun_raw_ts_saved"]["digest"] ==
          reference["node_esbuild_bundle_saved"]["digest"] and
          reference["bun_raw_ts_saved"]["dump_sha256"] ==
          reference["node_esbuild_bundle_saved"]["dump_sha256"])
    check("reference_bun_ts_vs_node_bundle_unseen",
          reference["bun_raw_ts_unseen"]["digest"] ==
          reference["node_esbuild_bundle_unseen"]["digest"] and
          reference["bun_raw_ts_unseen"]["dump_sha256"] ==
          reference["node_esbuild_bundle_unseen"]["dump_sha256"])

    sessions = {item["name"]: item for item in report["sessions"]}
    expected_names = {
        "node-js", "node-native-string", "node-native-shared",
        "bun-js", "bun-native-string", "bun-native-shared",
    }
    check("sessions_expected_configs", set(sessions) == expected_names,
          sorted(sessions))
    for name, item in sorted(sessions.items()):
        isolation = item["persistent"]["isolation"]
        check(f"sessions_{name}_isolation",
              item["isolation_ok"] is True and
              isolation["mutated_visible"] is True and
              isolation["state_observed_after_mutate"] is True and
              isolation["cleared_by_reset"] is True and
              isolation["post_reset_probe_ok"] is True and
              isolation["warm_tail_zero_all"] is True and
              isolation["reset_state_clean_all"] is True,
              isolation)
        check(f"sessions_{name}_counts",
              len(item["fresh"]) == 5 and
              len(item["persistent"]["cycles"]) == 5 and
              item["all_tail_zero"] is True and
              item["all_digests_match"] is True and
              all(entry["digest"] ==
                  report["workloads"][entry["workload"]]["output_digest"]
                  for entry in item["fresh"]),
              {"fresh": len(item["fresh"]),
               "cycles": len(item["persistent"]["cycles"])})
        check(f"sessions_{name}_tail_zero",
              item["persistent"]["cold"]["reply"].get("impl") != "native-shared" or
              item["persistent"]["cold"]["reply"].get("tail_zero") is True,
              item["persistent"]["cold"]["reply"].get("tail_zero"))
        check(f"sessions_{name}_medians",
              item["medians"]["fresh"]["process_total_ms"] > 0 and
              item["medians"]["persistent"]["cycle_ms"] > 0 and
              item["acquisition"]["fresh_startup_ready_ms"] > 0,
              item["medians"])

    expected_arms = {"js-owned"} | (
        {"native-string", "native-borrowed", "native-borrowed-decode",
         "native-shared-batch"})
    for runtime in ("node", "bun"):
        item = microbench[runtime]
        arm_names = {arm["name"] for arm in item["arms"]}
        check(f"microbench_{runtime}_arms",
              item["addon_supported"] is True and arm_names == expected_arms and
              all(arm["ns_per_op"] > 0 and arm["ops_per_second"] > 0
                  for arm in item["arms"]),
              sorted(arm_names))
        representation = item["representation"]
        check(f"microbench_{runtime}_representation",
              representation["representation_bytes"] > representation["text_bytes"] > 0 and
              representation["js_utf16_nominal_bytes"] > representation["text_bytes"] > 0 and
              representation["build"]["addon_require_ms"] > 0,
              {key: representation[key] for key in (
                  "text_bytes", "representation_bytes",
                  "js_utf16_nominal_bytes")})
        model = item["copy_model"]
        check(f"microbench_{runtime}_copy_model",
              model["native_string"]["input_utf16_bytes_copied_per_op_nominal"] > 0 and
              model["native_borrowed"]["input_bytes_copied_per_op"] == 0 and
              model["native_borrowed"]["output_bytes_written_per_op"] <
              model["native_string"]["result_bytes_per_op"],
              model)

    return checks, {
        "report_sha256": sha256_file(EVIDENCE / "report.json"),
        "parity": {runtime: sha256_file(EVIDENCE / f"parity-{runtime}.json")
                   for runtime in ("node", "bun")},
        "microbench": {runtime: sha256_file(EVIDENCE / f"microbench-{runtime}.json")
                       for runtime in ("node", "bun")},
        "reference": sha256_file(EVIDENCE / "reference.json"),
    }


def main() -> int:
    checks: list[dict] = []
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(LINT_TARGET)
    python_files = sorted(HERE.glob("*.py"))
    js_files = sorted(HERE.glob("*.mjs"))

    for path in python_files:
        checks.append(run_check(
            f"py_compile_{path.name}",
            [sys.executable, "-m", "py_compile", str(path)],
        ))
    ruff_candidates = [
        Path.cwd() / "ozagia" / ".venv" / "bin" / "ruff",
    ]
    ruff = next((path for path in ruff_candidates if path.is_file()), None)
    ruff_cmd = str(ruff) if ruff is not None else shutil.which("ruff")
    if ruff_cmd:
        checks.append(run_check(
            "ruff",
            [ruff_cmd, "check", *[str(path) for path in python_files]],
        ))
    else:
        checks.append({"name": "ruff", "ok": False, "detail": "ruff not found"})
    node = shutil.which("node") or "node"
    for path in js_files:
        checks.append(run_check(
            f"node_check_{path.name}",
            [node, "--check", str(path)],
        ))
    checks.append(run_check(
        "cargo_fmt_check",
        ["cargo", "fmt", "--manifest-path", str(NATIVE), "--", "--check"],
        env=env,
    ))
    checks.append(run_check(
        "cargo_clippy",
        ["cargo", "clippy", "--offline", "--manifest-path", str(NATIVE),
         "--all-targets", "--", "-D", "warnings"],
        env=env,
    ))
    checks.append(run_check(
        "cargo_test",
        ["cargo", "test", "--offline", "--manifest-path", str(NATIVE)],
        env=env,
    ))
    git_dir = Path("/tmp/opencode/claude-code-bench")
    if (git_dir / ".git").is_dir():
        checks.append(run_check(
            "upstream_git_status",
            ["git", "-C", str(git_dir), "status", "--porcelain"],
        ))

    evidence_checks, evidence_hashes = validate_evidence()
    all_ok = all(item["ok"] for item in checks) and all(
        item["ok"] for item in evidence_checks)
    result = {
        "schema": "ozma.claude_bench.resident.lint/1",
        "created_at": datetime.now(UTC).isoformat(),
        "all_ok": all_ok,
        "tool_checks": checks,
        "evidence_checks": evidence_checks,
        "evidence_hashes": evidence_hashes,
    }
    out = EVIDENCE / "lint.json"
    out.write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({
        "all_ok": all_ok,
        "tool_failures": [item["name"] for item in checks if not item["ok"]],
        "evidence_failures": [
            item["name"] for item in evidence_checks if not item["ok"]],
        "output": str(out),
    }, indent=2))
    return 0 if all_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
