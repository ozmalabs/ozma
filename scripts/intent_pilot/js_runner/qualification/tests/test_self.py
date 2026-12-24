#!/usr/bin/env python3
"""Self-test the qualification harness logic with independent mock artifacts.

The mock host/runner simulate the documented CLI, stderr markers, pty lifecycle,
addon mapping and negative controls.  This test never touches the real Copilot
entry or the unfinished selection/dispatch siblings.
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

QUAL_ROOT = Path(__file__).resolve().parent.parent
QUALIFY = QUAL_ROOT / "qualify.py"
MOCK_RUNNER = QUAL_ROOT / "mock/mock_runner.py"
MOCK_HOST_C = QUAL_ROOT / "mock/mock_host.c"
MOCK_REPORT = QUAL_ROOT / "results/mock_qualification.json"

sys.path.insert(0, str(QUAL_ROOT))
import qualify  # noqa: E402


def sha256_file(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def build_mock_layout(root):
    runner = root / "selection/target/release/ozma-run"
    host = root / "host/target/release/ozma-js"
    preload = root / "dispatch/preload.cjs"
    addon = root / "dispatch/target/release/libozma_dispatch.so"
    entry = root / "modules/@github/copilot/index.js"
    for path in (runner, host, preload, addon, entry):
        path.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(MOCK_RUNNER, runner)
    runner.chmod(0o755)
    subprocess.run(
        ["gcc", "-O2", "-Wall", "-Wextra", str(MOCK_HOST_C), "-o", str(host)],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    host.chmod(0o755)
    preload.write_text("// mock preload placeholder\n")
    addon.write_bytes(b"MOCK-ADDON" * 512)
    entry.write_text(
        "// independent mock entry; not the real pinned Copilot package\n"
        "process.stdout.write('mock-entry\\n');\n"
    )
    return runner, host, preload, addon, entry


def test_marker_parser_units():
    good = (
        b"normal warning\n"
        b'OZMA_JS_SELECTION {"selected": true, "reason": "mock"}\n'
        b'OZMA_JS_STATS {"native_calls": 1, "fallback_calls": 2, "peak_scratch_bytes": 3}\n'
        b"tail\n"
    )
    info, residual = qualify.check_mode_markers(
        "enabled", good, require_stats=True, require_calls=True
    )
    assert not info["issues"], info
    assert info["selection"] == {"selected": True, "reason": "mock"}
    assert info["stats"] == {
        "native_calls": 1,
        "fallback_calls": 2,
        "peak_scratch_bytes": 3,
    }
    assert residual == b"normal warning\ntail\n"

    wrong, _ = qualify.check_mode_markers(
        "disabled",
        b'OZMA_JS_SELECTION {"selected": true, "reason": "x"}\n',
    )
    assert wrong["issues"]

    missing, _ = qualify.check_mode_markers(
        "enabled",
        b'OZMA_JS_SELECTION {"selected": true, "reason": "x"}\n',
        require_stats=True,
    )
    assert missing["issues"]

    zero_calls, _ = qualify.check_mode_markers(
        "enabled",
        b'OZMA_JS_SELECTION {"selected": true, "reason": "x"}\n'
        b'OZMA_JS_STATS {"native_calls": 0, "fallback_calls": 0, "peak_scratch_bytes": 0}\n',
        require_stats=True,
        require_calls=True,
    )
    assert zero_calls["issues"]

    attributed, _ = qualify.check_mode_markers(
        "enabled",
        b'OZMA_JS_SELECTION {"selected": true, "reason": "posix-path-v1"}\n'
        b'OZMA_JS_STATS {"native_calls": 4, "fallback_calls": 2, "peak_scratch_bytes": 8, '
        b'"direct_entry_calls": 3, "direct_dirname_calls": 2, "direct_basename_calls": 1}\n',
        require_stats=True,
        require_attribution=True,
    )
    assert not attributed["issues"], attributed
    assert attributed["attribution"] == {
        "direct_entry_calls": 3,
        "direct_dirname_calls": 2,
        "direct_basename_calls": 1,
    }
    no_attribution, _ = qualify.check_mode_markers(
        "enabled",
        b'OZMA_JS_SELECTION {"selected": true, "reason": "x"}\n'
        b'OZMA_JS_STATS {"native_calls": 4, "fallback_calls": 2, "peak_scratch_bytes": 8}\n',
        require_stats=True,
        require_attribution=True,
    )
    assert no_attribution["issues"]

    try:
        qualify.extract_markers(b"OZMA_JS_SELECTION {not-json}\n")
    except qualify.MarkerError:
        pass
    else:
        raise AssertionError("malformed marker was not rejected")

    cleaned = qualify.sanitize(
        {"path": "/tmp/opencode/secret/file /home/alice/x /applications/data/x"}
    )
    assert cleaned["path"] == "<tmp> <home> <workspace>", cleaned


def main():
    with tempfile.TemporaryDirectory(
        prefix="ozma-js-qual-selftest-",
        dir="/tmp/opencode" if Path("/tmp/opencode").is_dir() else None,
    ) as tmp:
        root = Path(tmp)
        runner, host, preload, addon, entry = build_mock_layout(root)
        entry_sha = sha256_file(entry)
        report_path = root / "report.json"

        completed = subprocess.run(
            [
                sys.executable,
                str(QUALIFY),
                "--runner",
                str(runner),
                "--host",
                str(host),
                "--preload",
                str(preload),
                "--addon",
                str(addon),
                "--entry",
                str(entry),
                "--entry-sha256",
                entry_sha,
                "--output",
                str(report_path),
            ],
            cwd=str(QUAL_ROOT),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=180,
            text=True,
        )
        if completed.returncode != 0:
            print(completed.stdout)
            print(completed.stderr, file=sys.stderr)
            raise SystemExit(f"mock qualification failed rc={completed.returncode}")
        raw_text = report_path.read_text()
        assert str(root) not in raw_text, "temp path leaked into report"
        assert "/tmp/" not in raw_text, "unsanitized /tmp path in report"
        report = json.loads(raw_text)
        assert report["overall_pass"] is True, report["issues"]
        assert report["source_integrity"]["unchanged"] is True
        assert report["isolation"]["pass"] is True

        hv = report["checks"]["help_version_byte_exact"]
        assert hv["pass"] is True
        for flag in ("help", "version"):
            case = hv["cases"][flag]
            assert case["byte_exact"]["stdout_equal_across_modes"] is True
            assert case["modes"]["enabled"]["selection"]["selected"] is True
            assert case["modes"]["disabled"]["selection"]["selected"] is False
            assert case["modes"]["enabled"]["stats"] is not None
            assert case["modes"]["direct"]["stats"] is None

        attribution = report["checks"]["attribution_help_diagnostic"]
        assert attribution["pass"] is True, attribution
        assert attribution["timed"] is False
        assert attribution["policy"] == "posix-path-v1"
        assert attribution["same_cli"] is True
        assert attribution["env"] == {"OZMA_JS_ATTRIBUTION": "1"}
        assert attribution["stats"]["native_calls"] == 4
        assert attribution["attribution"]["direct_entry_calls"] > 0
        assert attribution["attribution"]["direct_dirname_calls"] > 0
        assert attribution["attribution"]["direct_basename_calls"] >= 0
        assert (
            attribution["attribution"]["direct_dirname_calls"]
            + attribution["attribution"]["direct_basename_calls"]
            == attribution["attribution"]["direct_entry_calls"]
            <= attribution["stats"]["native_calls"]
        )
        assert all(attribution["constraints"].values()), attribution["constraints"]
        assert attribution["stdout_matches_direct_help_byte_exact"] is True

        pty_check = report["checks"]["pty_behaviour_proc_maps_stats"]
        assert pty_check["pass"] is True, pty_check
        assert pty_check["proc_maps"]["same_executable_in_all_modes"] is True
        assert pty_check["proc_maps"]["addon_mapped_only_enabled"] is True
        assert pty_check["stats_required_calls"]["total_calls"] > 0
        for mode in ("enabled", "disabled", "direct"):
            mode_result = pty_check["modes"][mode]
            assert mode_result["confirmation"] is True
            assert mode_result["resize_redrew_prompt"] is True
            assert mode_result["interrupts_to_exit"] == 2
            assert mode_result["exit_status"] == 0

        negatives = report["checks"]["negative_controls"]
        assert negatives["pass"] is True, negatives
        assert negatives["missing_addon"]["selection"]["selected"] is False
        assert negatives["changed_entry"]["selection"]["selected"] is False
        assert negatives["changed_entry"]["stdout_matches_direct_byte_exact"] is True

        bench = report["checks"]["benchmark_peak_tree_pss_and_wall"]
        assert bench["pass"] is True, bench
        assert bench["claims"]["performance_gain_claimed"] is False
        assert bench["claims"]["memory_reduction_claimed"] is False
        assert (
            bench["method"]["attribution_env_absent_in_timing_comparisons"]
            is True
        )
        for workload in ("help", "terminal"):
            summary = bench["workloads"][workload]
            assert summary["pairs_completed"] == 3
            assert [p["order"] for p in summary["pairs"]] == ["AB", "BA", "AB"]
            assert len(summary["runs"]) == 6
            for run in summary["runs"]:
                assert run["peak_tree_pss_bytes"] > 0
                assert run["wall_ms"] > 0
                assert run["pss_samples"] > 0
                assert run["exit_code"] == 0
                assert run["attribution_env_present"] is False

        test_marker_parser_units()

        # Save a clearly marked sanitized mock report, never a real-integration claim.
        mock_report = dict(report)
        mock_report["mock_harness_self_test"] = True
        mock_report["mock_note"] = (
            "Generated with independent mock artifacts to test harness logic only; "
            "all measurements and selections are synthetic mock values, not real "
            "Copilot integration results, and no performance gain is claimed."
        )
        MOCK_REPORT.parent.mkdir(parents=True, exist_ok=True)
        MOCK_REPORT.write_text(json.dumps(mock_report, indent=2) + "\n")
        print(
            json.dumps(
                {
                    "self_test": "pass",
                    "mock_report": str(
                        MOCK_REPORT.relative_to(QUAL_ROOT)
                    ),
                    "report_overall_pass": report["overall_pass"],
                    "benchmark_pairs": {
                        "help": bench["workloads"]["help"]["pairs_completed"],
                        "terminal": bench["workloads"]["terminal"][
                            "pairs_completed"
                        ],
                    },
                    "sanitized": True,
                },
                indent=2,
            )
        )


if __name__ == "__main__":
    main()
