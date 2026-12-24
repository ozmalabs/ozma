"""Tests for the silent Rust rg bridge and the isolated Copilot grep probe."""

from __future__ import annotations

import json
import os
import tempfile
import unittest
from pathlib import Path

import probe


class BridgeTests(unittest.TestCase):
    def test_source_is_silent_exec_bridge_with_fixed_target(self) -> None:
        source = (probe.PROJECT_DIR / "src" / "main.rs").read_text()
        self.assertIn('const REAL_RG: &str = "/usr/bin/rg";', source)
        self.assertIn(".exec()", source)
        self.assertIn("forbid(unsafe_code)", source)
        for forbidden in (
            "println!",
            "eprintln!",
            "print!",
            "eprint!",
            "dbg!",
            "std::fs",
            "env::var(",
            "env::vars(",
            "std::io::stdout",
            "std::io::stderr",
            "File::",
            "OpenOptions",
        ):
            self.assertNotIn(forbidden, source)

    def test_bridge_forwards_exact_args_stdin_stdout_and_status(self) -> None:
        bridge = probe.build_bridge()
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(
            prefix="copilot-search-bridge-test-", dir=base
        ) as temp_dir:
            root = Path(temp_dir)
            os.chmod(root, 0o700)
            checks = probe.run_bridge_checks(bridge, root)
        self.assertEqual(checks["direct_cases"], 3)
        self.assertEqual(checks["direct_exact_matches"], 3)
        self.assertEqual(checks["direct_bridge_invocations"], 3)
        self.assertTrue(checks["stdin_forwarded"])
        self.assertTrue(checks["stdout_exact"])
        self.assertTrue(checks["stderr_exact"])
        self.assertTrue(checks["exit_status_exact"])


@unittest.skipUnless(
    probe.DEFAULT_COPILOT.is_file(), "pinned Copilot CLI binary is not present"
)
class CopilotProbeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.report = probe.run_probe()

    def test_probe_is_feasible_and_count_only(self) -> None:
        report = self.report
        self.assertTrue(report["feasible"])
        self.assertTrue(report["copilot"]["tool_results_identical"])
        self.assertTrue(report["copilot"]["dispatched_to_bridge"])
        self.assertEqual(report["copilot"]["synthetic_grep_calls"], 4)

        default = report["copilot"]["default"]
        delegated = report["copilot"]["delegated"]
        self.assertEqual(default["copilot_version"], "1.0.129")
        self.assertEqual(delegated["copilot_version"], "1.0.129")
        self.assertEqual(default["model_requests"], 5)
        self.assertEqual(delegated["model_requests"], 5)
        self.assertEqual(default["tool_results"], 4)
        self.assertEqual(delegated["tool_results"], 4)
        self.assertEqual(default["tool_execution_events"], 4)
        self.assertEqual(delegated["tool_execution_events"], 4)
        self.assertTrue(default["grep_only_tools"])
        self.assertTrue(delegated["grep_only_tools"])
        self.assertTrue(default["exit_code_zero"])
        self.assertTrue(delegated["exit_code_zero"])
        self.assertEqual(default["stderr_bytes"], 0)
        self.assertEqual(delegated["stderr_bytes"], 0)
        self.assertEqual(default["bridge_opens"], 0)
        self.assertEqual(delegated["bridge_opens"], 4)
        self.assertEqual(
            default["tool_result_total_bytes"],
            delegated["tool_result_total_bytes"],
        )

        isolation = report["isolation"]
        for key in (
            "temporary_home",
            "temporary_copilot_home",
            "offline_mode",
            "loopback_model_only",
            "grep_only_tool",
            "owned_private_scratch",
            "bridge_path_only_in_delegated_run",
        ):
            self.assertTrue(isolation[key], key)
        self.assertFalse(isolation["bridge_logging"])
        self.assertFalse(isolation["user_config_or_account_used"])

        bridge = report["bridge"]
        self.assertEqual(bridge["direct_cases"], 3)
        self.assertEqual(bridge["direct_exact_matches"], 3)
        self.assertEqual(bridge["direct_bridge_invocations"], 3)
        self.assertTrue(bridge["stdin_forwarded"])
        self.assertTrue(bridge["stdout_exact"])
        self.assertTrue(bridge["stderr_exact"])
        self.assertTrue(bridge["exit_status_exact"])

        for claim in ("speed", "memory", "replacement of the main JS process"):
            self.assertIn(claim, report["not_claimed"])

    def test_committed_report_matches_live_probe(self) -> None:
        committed = json.loads(
            (probe.PROJECT_DIR / "report.json").read_text()
        )
        self.assertEqual(committed, self.report)

    def test_report_contains_no_queries_paths_output_or_env(self) -> None:
        serialized = json.dumps(self.report)
        for forbidden in (
            "needle",
            "NEEDLE",
            "absent-synthetic-token",
            "alpha.txt",
            "beta.md",
            "gamma.log",
            "synthetic alpha one",
            "no synthetic match",
            "No files found",
            "SYNTHETIC_PROBE_DONE",
            "synthetic-loopback-fixture",
            "http://",
            "127.0.0.1",
            "/tmp/",
            "COPILOT_",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "HOME",
        ):
            self.assertNotIn(forbidden, serialized)


if __name__ == "__main__":
    unittest.main()
