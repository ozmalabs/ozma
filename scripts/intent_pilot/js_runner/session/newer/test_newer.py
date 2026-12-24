#!/usr/bin/env python3
"""Automated checks for the separate 1.0.63 JS-fallback/BYOK research probe."""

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


class UtilityTests(unittest.TestCase):
    def test_normalize_space(self):
        self.assertEqual(probe.normalize_space(" a\n  b\tc "), "a b c")

    def test_tree_digest_detects_mutation_and_counts_files(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-newer-test-", dir=base) as tmp:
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


class DocumentationParserTests(unittest.TestCase):
    MAIN = (
        "Usage: copilot [options]\nHelp Topics:\n"
        "  environment  Environment Variables\n"
        "  config       Configuration Settings\n"
        "  providers    Custom Model Providers (BYOK)\n\nExamples:\n"
        "  $ copilot\n"
    )
    ENV = (
        "Environment Variables:\n"
        "  `COPILOT_MODEL`: optionally set the agent model.\n"
        "  `COPILOT_OFFLINE`: set to \"true\" to enable offline mode. Requires a "
        "local model provider (COPILOT_PROVIDER_BASE_URL).\n"
        "  `COPILOT_PROVIDER_BASE_URL`: API endpoint URL for a custom model "
        "provider (BYOK). When set, the CLI uses this provider instead of GitHub "
        "Copilot's model routing. GitHub authentication is not required.\n"
        "  `COPILOT_PROVIDER_TYPE`: provider type when using BYOK. One of "
        "\"openai\" (default), \"azure\", or \"anthropic\".\n"
        "  `COPILOT_PROVIDER_API_KEY`: API key for the custom provider. Optional "
        "for local providers like Ollama.\n"
    )
    PROVIDERS = (
        "Custom Model Providers (BYOK):\n"
        "  Set the COPILOT_PROVIDER_BASE_URL environment variable to activate "
        "BYOK mode. GitHub authentication is not required when using a custom "
        "provider.\n"
        '  COPILOT_PROVIDER_TYPE  "openai" (default), "azure", or "anthropic"\n'
        "  A model is required for BYOK. Set COPILOT_MODEL, "
        "COPILOT_PROVIDER_MODEL_ID, or --model.\n"
    )
    RESULTS = {
        "help providers": {"stdout_sha256": "a" * 64},
        "help environment": {"stdout_sha256": "b" * 64},
        "--help": {"stdout_sha256": "c" * 64},
    }

    def test_documented_byok_positive(self):
        docs = probe.parse_byok_documentation(
            {
                "--help": self.MAIN,
                "help environment": self.ENV,
                "help providers": self.PROVIDERS,
                "help config": "",
            },
            self.RESULTS,
        )
        self.assertTrue(docs["documented_account_free_loopback_byok"])
        self.assertTrue(docs["github_auth_not_required"])
        self.assertTrue(docs["base_url_activates_byok"])
        self.assertTrue(docs["model_required_for_byok"])
        self.assertTrue(docs["offline_requires_local_provider"])
        self.assertIn("providers", docs["help_topics"])
        self.assertEqual(
            docs["provider_types"], ["openai", "azure", "anthropic"]
        )
        self.assertIn("COPILOT_PROVIDER_BASE_URL", docs["documented_provider_env_vars"])

    def test_missing_documentation_negative(self):
        docs = probe.parse_byok_documentation(
            {
                "--help": "Usage: copilot [options]\nCommands:\n  help\n",
                "help environment": "Environment Variables:\n  `COPILOT_MODEL`: model\n",
                "help providers": "",
                "help config": "",
            },
            self.RESULTS,
        )
        self.assertFalse(docs["documented_account_free_loopback_byok"])
        self.assertFalse(docs["github_auth_not_required"])
        self.assertEqual(docs["conclusion"], "not supported by documented features")


def assert_report_ok(case: unittest.TestCase, report: dict) -> None:
    case.assertEqual(probe.validate_report(report), [])
    case.assertEqual(report["package"]["version"], "1.0.63")
    case.assertEqual(report["package"]["commit"], "c440c72e8c")
    case.assertTrue(report["package"]["unchanged"])
    case.assertFalse(report["package"]["optional_native_package_present"])
    for name, digest in probe.EXPECTED_HASHES.items():
        case.assertEqual(report["package"]["files"][name]["sha256"], digest)
    case.assertTrue(report["documented_byok"]["documented_account_free_loopback_byok"])
    case.assertEqual(
        report["documented_byok"]["conclusion"],
        "supported by documented BYOK; GitHub login/token not required",
    )
    case.assertEqual(report["network"]["interfaces"], ["lo"])
    case.assertEqual(report["network"]["external_connect"], "denied")
    case.assertEqual(report["network"]["loopback_connect"], "allowed")
    case.assertFalse(report["network"]["default_route_present"])
    case.assertTrue(report["embedded_js_runs"]["npm_loader_boundary"][
        "blocked_by_node_version_check"
    ])
    case.assertTrue(report["embedded_js_runs"]["acp_boundary"][
        "authentication_required"
    ])
    session = report["provider_session"]
    case.assertEqual(session["cli"]["exit_status"], 0)
    case.assertTrue(session["cli"]["reply_ok_seen"])
    case.assertFalse(session["cli"]["login_prompt_seen"])
    case.assertEqual(len(session["server_requests"]), 1)
    request = session["server_requests"][0]
    case.assertEqual(request["method"], "POST")
    case.assertEqual(request["path"], "/v1/messages")
    case.assertEqual(request["model"], "claude-sonnet-4.6")
    case.assertTrue(request["stream"])
    case.assertEqual(request["auth_headers"], [])
    case.assertEqual(session["credentials"]["request_auth_headers"], [])
    case.assertFalse(session["credentials"]["github_token_env_present"])
    case.assertFalse(session["credentials"]["provider_api_key_env_present"])
    proof = session["proc_proof"]
    case.assertEqual(proof["exe_basenames"], ["ozma-js"])
    case.assertEqual(proof["process_count"], 1)
    case.assertTrue(proof["all_executables_same_as_ozma_js"])
    case.assertTrue(proof["all_exe_hashes_match_ozma_js"])
    case.assertTrue(proof["libnode_mapped"])
    case.assertEqual(proof["native_copilot_mappings"], 0)
    case.assertFalse(proof["external_copilot_binary_seen"])
    case.assertTrue(session["log_markers"]["offline_mode_logged"])
    case.assertTrue(session["log_markers"]["custom_provider_anthropic_logged"])
    case.assertFalse(session["trusted_folder_persisted"])
    case.assertTrue(session["workdir_unchanged"])
    case.assertTrue(session["disposable_cleaned"])
    requirements = report["requirements"]
    case.assertTrue(requirements["local_synthetic_provider_used"])
    case.assertTrue(requirements["provider_request_succeeded"])
    case.assertFalse(requirements["github_login_or_token_used"])
    case.assertFalse(requirements["provider_credentials_used"])
    case.assertFalse(requirements["ambient_user_home_used"])
    case.assertFalse(requirements["external_network_allowed"])
    case.assertTrue(requirements["network_denial_enforced"])
    case.assertTrue(requirements["no_external_copilot_binary"])
    case.assertTrue(requirements["proc_proof_captured"])
    case.assertTrue(requirements["no_upstream_edits"])
    case.assertFalse(requirements["preview_pins_replaced"])
    case.assertTrue(report["limits"])


def assert_sanitized(case: unittest.TestCase, text: str) -> None:
    forbidden = [
        r"/tmp/",
        r"/home/",
        r"/applications/",
        r"/root/",
        r"ghp_[A-Za-z0-9]",
        r"github_pat_",
        r"sk-ant-",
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
        text = self.report_path.read_text()
        assert_sanitized(self, text)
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
    def test_full_probe_end_to_end(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-newer-t-", dir=base) as tmp:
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
