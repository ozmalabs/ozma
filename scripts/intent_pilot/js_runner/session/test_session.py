#!/usr/bin/env python3
"""Automated checks for the J5/J9 session feasibility probe."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import probe  # noqa: E402


class TerminalAndDigestTests(unittest.TestCase):
    def test_terminal_text_strips_ansi_and_normalizes_crlf(self):
        raw = b"\x1b[31mhello\x1b[0m\r\nworld\x1b[?2004h\x1b]0;title\x07!"
        self.assertEqual(probe.terminal_text(raw), "hello\nworld!")

    def test_tree_digest_detects_mutation_and_counts_files(self):
        with tempfile.TemporaryDirectory(
            dir="/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        ) as tmp:
            root = Path(tmp)
            (root / "a.txt").write_text("one")
            (root / "sub").mkdir()
            (root / "sub" / "b.txt").write_text("two")
            first, count = probe.tree_digest(root)
            self.assertEqual(count, 2)
            second, count2 = probe.tree_digest(root)
            self.assertEqual((first, count), (second, count2))
            (root / "sub" / "b.txt").write_text("changed")
            third, count3 = probe.tree_digest(root)
            self.assertNotEqual(first, third)
            self.assertEqual(count3, 2)


class DocumentedFeaturesTests(unittest.TestCase):
    BASE_HELP = {
        "--help": (
            "Usage: copilot [options]\n"
            "  --model <model>  Set the AI model\n"
            "Commands:\n  help [topic]\n"
        ),
        "help environment": (
            "Environment Variables:\n"
            "  `COPILOT_AUTO_UPDATE`: disable updates\n"
            "  `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN` (in order of "
            "precedence): an authentication token\n"
        ),
        "help config": (
            "Configuration Settings:\n"
            "  `model`: AI model to use\n"
            '    - "gpt-5"\n'
            '    - "claude-sonnet-4.5"\n'
            "  `theme`: theme\n"
        ),
        "help commands": "Interactive Mode Commands:\n  /login  Log in to Copilot\n",
    }
    BASE_README = "Prerequisites:\n- An **active Copilot subscription**.\n"

    def test_baseline_reports_github_auth_and_no_provider(self):
        docs = probe.documented_features(self.BASE_HELP, self.BASE_README)
        self.assertEqual(
            docs["auth_env_names"],
            ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"],
        )
        self.assertTrue(docs["interactive_login_command_documented"])
        self.assertTrue(docs["readme_requires_active_subscription"])
        self.assertTrue(docs["authentication_required"])
        self.assertFalse(docs["provider_mechanism_documented"])
        self.assertFalse(docs["account_free_loopback_provider"])
        self.assertEqual(
            docs["documented_models"], ["gpt-5", "claude-sonnet-4.5"]
        )

    def test_provider_cli_flag_positive_control_without_auth(self):
        help_texts = dict(self.BASE_HELP)
        help_texts["--help"] = self.BASE_HELP["--help"] + "  --base-url <url>\n"
        help_texts["help environment"] = "Environment Variables:\n  `COPILOT_MODEL`: model\n"
        help_texts["help commands"] = "Interactive Mode Commands:\n  /help\n"
        docs = probe.documented_features(help_texts, "Local only.\n")
        self.assertTrue(docs["cli_provider_or_endpoint_flag"])
        self.assertTrue(docs["provider_mechanism_documented"])
        self.assertFalse(docs["authentication_required"])
        self.assertTrue(docs["account_free_loopback_provider"])
        self.assertEqual(docs["conclusion"], "supported")

    def test_provider_env_positive_control(self):
        help_texts = dict(self.BASE_HELP)
        help_texts["--help"] = "Usage: copilot [options]\n"
        help_texts["help environment"] = (
            "Environment Variables:\n  `OPENAI_BASE_URL`: custom loopback url\n"
        )
        help_texts["help commands"] = "Interactive Mode Commands:\n  /help\n"
        docs = probe.documented_features(help_texts, "Local only.\n")
        self.assertEqual(docs["env_provider_or_endpoint_vars"], ["OPENAI_BASE_URL"])
        self.assertTrue(docs["account_free_loopback_provider"])

    def test_provider_config_positive_control(self):
        help_texts = dict(self.BASE_HELP)
        help_texts["--help"] = "Usage: copilot [options]\n"
        help_texts["help environment"] = "Environment Variables:\n  `COPILOT_MODEL`: model\n"
        help_texts["help config"] = (
            "Configuration Settings:\n"
            "  `provider`: custom provider\n"
            "  `model`: AI model\n"
        )
        help_texts["help commands"] = "Interactive Mode Commands:\n  /help\n"
        docs = probe.documented_features(help_texts, "Local only.\n")
        self.assertEqual(docs["config_provider_settings"], ["provider"])
        self.assertTrue(docs["account_free_loopback_provider"])


def assert_report_ok(case: unittest.TestCase, report: dict) -> None:
    case.assertEqual(probe.validate_report(report), [])
    case.assertEqual(report["package"]["version"], "0.0.369")
    case.assertEqual(report["package"]["commit"], "83653a1")
    case.assertEqual(report["package"]["entry_sha256"], probe.EXPECTED_ENTRY_SHA256)
    case.assertTrue(report["package"]["unchanged"])
    case.assertFalse(report["provider_capability"]["account_free_loopback_provider"])
    case.assertFalse(
        report["requirements"]["documented_account_free_loopback_provider"]
    )
    case.assertFalse(report["requirements"]["interactive_provider_test_performed"])
    case.assertTrue(report["requirements"]["network_denial_enforced"])
    case.assertFalse(report["requirements"]["login_attempted"])
    case.assertFalse(report["requirements"]["credentials_used"])
    case.assertFalse(report["requirements"]["ambient_user_home_used"])
    case.assertEqual(report["network"]["interfaces"], ["lo"])
    case.assertEqual(report["network"]["external_connect"], "denied")
    case.assertEqual(report["network"]["loopback_connect"], "allowed")
    case.assertFalse(report["network"]["default_route_present"])
    case.assertTrue(report["parity"]["all_required"])
    case.assertEqual(set(report["hosts"]), {"node", "bun", "ozma"})
    for name, host in report["hosts"].items():
        for label, _ in probe.HELP_TOPICS:
            topic = host["scenarios"]["help"][label]
            case.assertTrue(topic["clean_exit"], f"{name}/{label}")
            case.assertFalse(topic["trust_prompt_seen"], f"{name}/{label}")
        interruption = host["scenarios"]["interrupt_exit"]
        case.assertEqual(interruption["interrupts_to_exit"], 2, name)
        case.assertEqual(interruption["exit_status"], 0, name)
        case.assertIsNone(interruption["signal"], name)
        case.assertTrue(interruption["zero_premium_requests_reported"], name)
        case.assertTrue(interruption["zero_code_changes_reported"], name)
    case.assertTrue(report["limits"])


def assert_sanitized(case: unittest.TestCase, text: str) -> None:
    forbidden = [
        r"/tmp/",
        r"/home/",
        r"/applications/",
        r"/root/",
        r"ghp_[A-Za-z0-9]",
        r"github_pat_",
        r"Bearer\s",
        r"session-[0-9a-f]{8}-",
        r"\bHOME=",
        r"\bGITHUB_TOKEN=",
    ]
    for pattern in forbidden:
        case.assertIsNone(
            re.search(pattern, text), f"sanitized report leaked {pattern}"
        )


class StoredReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report_path = HERE / "results" / "session.json"
        cls.report = json.loads(cls.report_path.read_text())

    def test_stored_report_invariants(self):
        assert_report_ok(self, self.report)

    def test_stored_report_is_sanitized(self):
        assert_sanitized(self, self.report_path.read_text())
        assert_sanitized(self, json.dumps(self.report, sort_keys=True))


class NetworkIsolationTests(unittest.TestCase):
    def test_net_check_only_enforces_loopback_only(self):
        proc = subprocess.run(
            [sys.executable, str(HERE / "probe.py"), "--net-check-only"],
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        policy = json.loads(proc.stdout)
        self.assertEqual(policy["interfaces"], ["lo"])
        self.assertFalse(policy["default_route_present"])
        self.assertEqual(policy["loopback_connect"], "allowed")
        self.assertEqual(policy["external_connect"], "denied")
        self.assertFalse(policy["credentials_in_child_env"])


class FullProbeTests(unittest.TestCase):
    def test_full_probe_end_to_end_parity(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-session-test-", dir=base) as tmp:
            output = Path(tmp) / "report.json"
            proc = subprocess.run(
                [sys.executable, str(HERE / "probe.py"), "--output", str(output)],
                capture_output=True,
                text=True,
                timeout=180,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            text = output.read_text()
            report = json.loads(text)
            assert_report_ok(self, report)
            assert_sanitized(self, text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
