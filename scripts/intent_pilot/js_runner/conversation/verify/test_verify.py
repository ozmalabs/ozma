#!/usr/bin/env python3
"""Automated checks for the linked-conversation verification harness."""

from __future__ import annotations

import copy
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE))
import verify  # noqa: E402

PACKAGE_ROOT = Path("/tmp/opencode/ozma-js-newer/node_modules/@github/copilot")
ENGINE24_HOST = Path(
    "/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js"
)

FORBIDDEN_REPORT_PATTERNS = [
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
    r"0cb916db-26aa-40f2-86b5-1ba81b225fd2",
]


def assert_sanitized(case: unittest.TestCase, text: str) -> None:
    for pattern in FORBIDDEN_REPORT_PATTERNS:
        case.assertIsNone(re.search(pattern, text), f"report leaked {pattern}")


class UnitTests(unittest.TestCase):
    def test_arm_names_and_commands(self):
        self.assertEqual(verify.resolve_arm_names(None, False), list(verify.ARM_ORDER))
        self.assertEqual(verify.resolve_arm_names("all", False), list(verify.ARM_ORDER))
        self.assertEqual(verify.resolve_arm_names("direct", True), ["direct"])
        self.assertEqual(
            verify.resolve_arm_names("low-memory-only,dispatch", False),
            ["dispatch", "low_memory_only"],
        )
        paths = {
            "host": Path("/h/ozma-js"),
            "preload": Path("/d/preload.cjs"),
            "addon": Path("/d/libozma_dispatch.so"),
            "selector": Path("/p/ozma-chat-run"),
            "entry": Path("/e/index.js"),
        }
        direct = verify.build_arm_command(
            verify.ARM_SPECS["direct"], paths, ["-p", "x"]
        )
        self.assertEqual(direct, ["/h/ozma-js", "/e/index.js", "-p", "x"])
        dispatch = verify.build_arm_command(
            verify.ARM_SPECS["dispatch"], paths, ["-p", "x"]
        )
        self.assertEqual(
            dispatch,
            [
                "/p/ozma-chat-run",
                "--host",
                "/h/ozma-js",
                "--preload",
                "/d/preload.cjs",
                "--addon",
                "/d/libozma_dispatch.so",
                "--stats",
                "/e/index.js",
                "-p",
                "x",
            ],
        )
        low_only = verify.build_arm_command(
            verify.ARM_SPECS["low_memory_only"], paths, ["-p", "x"]
        )
        self.assertEqual(
            low_only[low_only.index("--stats") : low_only.index("/e/index.js")],
            ["--stats", "--disable", "--low-memory"],
        )
        combined = verify.build_arm_command(
            verify.ARM_SPECS["combined"], paths, ["-p", "x"]
        )
        self.assertEqual(
            combined[combined.index("--stats") : combined.index("/e/index.js")],
            ["--stats", "--low-memory"],
        )

    def test_app_args_use_documented_session_linking(self):
        self.assertIn(f"--session-id={verify.SESSION_UUID}", verify.app_args(1))
        self.assertIn(f"--resume={verify.SESSION_UUID}", verify.app_args(2))
        self.assertIn(f"--session-id={verify.SESSION_UUID}", verify.app_args(3))
        for turn in (1, 2, 3):
            args = verify.app_args(turn)
            self.assertIn("--disable-builtin-mcps", args)
            self.assertIn("--model", args)
            self.assertIn("--silent", args)
            self.assertFalse(any(verify.is_permission_flag(a) for a in args))
            self.assertFalse(any(a.startswith("--allow-all") for a in args))

    def test_marker_parser_positive_and_negative(self):
        stderr = (
            b"normal residual\n"
            b'OZMA_JS_SELECTION {"selected":true,"reason":"selected"}\n'
            b'OZMA_JS_STATS {"native_calls":12,"fallback_calls":0,"peak_scratch_bytes":184}\n'
            b"tail\n"
        )
        selection, stats, residual, issues = verify.split_selector_markers(stderr)
        self.assertEqual(issues, [])
        self.assertEqual(selection, [{"selected": True, "reason": "selected"}])
        self.assertEqual(
            stats,
            [{"native_calls": 12, "fallback_calls": 0, "peak_scratch_bytes": 184}],
        )
        self.assertEqual(residual, b"normal residual\ntail\n")
        self.assertEqual(verify.validate_stats_object(stats[0]), [])

        bad, _, _, issues = verify.split_selector_markers(
            b'OZMA_JS_SELECTION {"selected":"true","reason":"selected"}\n'
        )
        self.assertEqual(bad, [])
        self.assertTrue(issues)
        malformed, _, _, issues = verify.split_selector_markers(
            b"OZMA_JS_STATS {not-json}\n"
        )
        self.assertEqual(malformed, [])
        self.assertTrue(issues)
        for bad_stats in (
            {"native_calls": True, "fallback_calls": 0, "peak_scratch_bytes": 1},
            {"native_calls": "1", "fallback_calls": 0, "peak_scratch_bytes": 1},
            {"native_calls": -1, "fallback_calls": 0, "peak_scratch_bytes": 1},
            {
                "native_calls": 1,
                "fallback_calls": 0,
                "peak_scratch_bytes": 1,
                "direct_entry_calls": 1,
            },
            {"native_calls": 1, "fallback_calls": 0, "peak_scratch_bytes": 999999},
        ):
            self.assertTrue(verify.validate_stats_object(bad_stats))

    def test_request_marker_analysis(self):
        messages = [
            {"role": "user", "content": [{"type": "text", "text": verify.PROMPTS[0]}]},
            {
                "role": "assistant",
                "content": [{"type": "text", "text": verify.REPLIES[0]}],
            },
            {"role": "user", "content": [{"type": "text", "text": verify.PROMPTS[1]}]},
        ]
        payload = {"model": verify.MODEL, "stream": True, "messages": messages}
        record = {
            "method": "POST",
            "path": "/v1/messages",
            "model": verify.MODEL,
            "stream": True,
            "bytes": 100,
            "auth_headers": [],
        }
        report, issues = verify.analyze_request(payload, record, 2, 1)
        self.assertEqual(issues, [])
        self.assertTrue(report["valid"])
        self.assertTrue(report["linked_history_complete"])
        self.assertEqual(report["prompt_markers_present"], [1, 2])
        self.assertEqual(report["reply_markers_present"], [1])
        self.assertEqual(report["tool_use_blocks"], 0)
        self.assertEqual(report["tool_result_blocks"], 0)

        bad_payload = copy.deepcopy(payload)
        bad_payload["messages"][1]["content"].append(
            {"type": "tool_use", "name": "shell", "input": {}}
        )
        report, issues = verify.analyze_request(bad_payload, record, 2, 1)
        self.assertFalse(report["valid"])
        self.assertEqual(report["tool_use_blocks"], 1)
        self.assertTrue(issues)

        bad_record = dict(record, auth_headers=["authorization"])
        report, issues = verify.analyze_request(payload, bad_record, 2, 1)
        self.assertFalse(report["valid"])
        self.assertTrue(issues)

        future_payload = copy.deepcopy(payload)
        future_payload["messages"][2]["content"][0]["text"] += (
            " " + verify.PROMPTS[2]
        )
        report, issues = verify.analyze_request(future_payload, record, 2, 1)
        self.assertFalse(report["valid"])
        self.assertTrue(issues)


class LoaderExtensionUnitTests(unittest.TestCase):
    def test_pinned_entry_specs_and_tamper_rejection(self):
        self.assertEqual(set(verify.ENTRY_SPECS), {"index.js", "npm-loader.js"})
        self.assertEqual(
            verify.ENTRY_SPECS["index.js"]["sha256"],
            "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d",
        )
        self.assertEqual(
            verify.ENTRY_SPECS["npm-loader.js"]["sha256"],
            "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b",
        )
        if (PACKAGE_ROOT / "npm-loader.js").is_file():
            info = verify.entry_spec_for(
                (PACKAGE_ROOT / "npm-loader.js").resolve(), PACKAGE_ROOT.resolve()
            )
            self.assertEqual(info["file"], "npm-loader.js")
            self.assertEqual(info["kind"], "loader")
            self.assertTrue(info["pinned_digest_match"])
            self.assertEqual(info["bytes"], 1310)
            index_info = verify.entry_spec_for(
                (PACKAGE_ROOT / "index.js").resolve(), PACKAGE_ROOT.resolve()
            )
            self.assertEqual(index_info["file"], "index.js")
            self.assertEqual(index_info["kind"], "index")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "npm-loader.js").write_text("altered loader\n")
            with self.assertRaises(SystemExit):
                verify.entry_spec_for(root / "npm-loader.js", root)
            with self.assertRaises(SystemExit):
                verify.entry_spec_for(root / "other.js", root)

    def test_multiple_stats_lines_loader_and_strict_index(self):
        one = {"native_calls": 4, "fallback_calls": 0, "peak_scratch_bytes": 184}
        two = {"native_calls": 9, "fallback_calls": 1, "peak_scratch_bytes": 266}
        self.assertEqual(verify.aggregate_stats([one, two]), {
            "native_calls": 13,
            "fallback_calls": 1,
            "peak_scratch_bytes": 266,
        })
        self.assertEqual(verify.validate_stats_lines([one, two], "npm-loader.js", True), [])
        self.assertTrue(verify.validate_stats_lines([one, two], "index.js", True))
        self.assertEqual(verify.validate_stats_lines([one], "index.js", True), [])
        self.assertTrue(verify.validate_stats_lines([], "npm-loader.js", True))
        self.assertTrue(verify.validate_stats_lines([one], "npm-loader.js", False))
        bad = dict(one, native_calls="4")
        self.assertTrue(verify.validate_stats_lines([bad], "npm-loader.js", True))

    def test_child_env_clean_and_ambient_rejection(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            home = root / "home"
            home.mkdir()
            env = verify.probe.child_env(
                root,
                home,
                {
                    "COPILOT_PROVIDER_BASE_URL": "http://127.0.0.1:1234",
                    "COPILOT_PROVIDER_TYPE": "anthropic",
                    "COPILOT_MODEL": verify.MODEL,
                },
            )
            report = verify.child_env_report(env)
            self.assertTrue(report["clean"])
            self.assertTrue(report["expected_keys_only"])
            self.assertTrue(report["fixed_path_only"])
            self.assertEqual(report["forbidden_keys_present"], [])
            self.assertEqual(report["credential_env_keys_present"], [])
            dirty = dict(env)
            dirty["NODE_OPTIONS"] = "--require=/tmp/ambient.cjs"
            dirty["GITHUB_TOKEN"] = "not-a-real-token"
            dirty["OZMA_JS_STATS"] = "1"
            report = verify.child_env_report(dirty)
            self.assertFalse(report["clean"])
            self.assertFalse(report["expected_keys_only"])
            self.assertIn("NODE_OPTIONS", report["forbidden_keys_present"])
            self.assertIn("OZMA_JS_STATS", report["forbidden_keys_present"])
            self.assertIn("GITHUB_TOKEN", report["credential_env_keys_present"])

    def test_optional_native_package_guard(self):
        with tempfile.TemporaryDirectory() as tmp:
            package_root = Path(tmp) / "node_modules/@github/copilot"
            package_root.mkdir(parents=True)
            self.assertEqual(verify.optional_native_package_paths(package_root), [])
            sibling = package_root.parent / "copilot-linux-x64"
            sibling.mkdir()
            self.assertEqual(
                verify.optional_native_package_paths(package_root),
                ["copilot-linux-x64"],
            )


class IsolationTests(unittest.TestCase):
    def test_net_check_only_enforces_loopback_only(self):
        proc = subprocess.run(
            [sys.executable, str(HERE / "verify.py"), "--net-check-only"],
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


class StoredReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report_path = HERE / "results" / "conversation.json"
        cls.text = cls.report_path.read_text()
        cls.report = json.loads(cls.text)

    def test_stored_report_valid_and_sanitized(self):
        self.assertEqual(verify.validate_report(self.report), [])
        assert_sanitized(self, self.text)
        assert_sanitized(self, json.dumps(self.report, sort_keys=True))
        self.assertIn("direct", self.report["arms_executed"])
        self.assertIn("direct", self.report["arms"])

    def test_validator_rejects_tampered_output_or_maps(self):
        tampered = copy.deepcopy(self.report)
        tampered["arms"]["direct"]["turns"][0]["exit_status"] = 1
        self.assertTrue(verify.validate_report(tampered))
        tampered = copy.deepcopy(self.report)
        direct_turn = tampered["arms"]["direct"]["turns"][0]
        direct_turn["proc_proof"]["native_copilot_mappings"] = 1
        self.assertTrue(verify.validate_report(tampered))
        tampered = copy.deepcopy(self.report)
        direct_turn = tampered["arms"]["direct"]["turns"][0]
        direct_turn["request"]["prompt_markers_present"] = [1, 2]
        self.assertTrue(verify.validate_report(tampered))


class LoaderStoredReportTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report_path = HERE / "results" / "loader-direct.json"
        cls.text = cls.report_path.read_text()
        cls.report = json.loads(cls.text)

    def test_loader_report_valid_sanitized_and_pinned(self):
        self.assertEqual(verify.validate_report(self.report), [])
        assert_sanitized(self, self.text)
        entry = self.report["entry"]
        self.assertEqual(entry["file"], "npm-loader.js")
        self.assertEqual(entry["kind"], "loader")
        self.assertEqual(
            entry["sha256"],
            "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b",
        )
        self.assertEqual(entry["bytes"], 1310)
        self.assertTrue(entry["pinned_digest_match"])
        runtime = self.report["host_runtime"]
        self.assertGreaterEqual(runtime["node_major"], 24)
        self.assertIn("libnode.so.137", runtime["libnode_basenames"])
        guard = self.report["native_executable_guard"]
        self.assertEqual(guard["optional_platform_packages_present"], [])
        self.assertFalse(guard["native_executable_permitted"])
        self.assertTrue(guard["all_process_executables_embedded_host"])
        self.assertEqual(self.report["arms_executed"], ["direct"])
        arm = self.report["arms"]["direct"]
        self.assertTrue(arm["state"]["clean_env"])
        self.assertEqual(
            set(arm["state"]["environment"]["keys"]),
            verify.EXPECTED_CHILD_ENV_KEYS,
        )
        self.assertFalse(arm["state"]["environment"]["ambient_env_forwarded"])
        for turn in arm["turns"]:
            self.assertTrue(turn["stdout_matches_expected"])
            self.assertEqual(turn["proc_proof"]["exe_basenames"], ["ozma-js"])
            self.assertEqual(turn["proc_proof"]["libnode_basenames"], ["libnode.so.137"])
            self.assertEqual(turn["proc_proof"]["native_copilot_mappings"], 0)
            self.assertFalse(turn["proc_proof"]["external_copilot_binary_seen"])
            self.assertFalse(turn["process_maps"]["native_executable_cmdline_seen"])


class DirectIntegrationTests(unittest.TestCase):
    def test_direct_three_linked_prompts_end_to_end(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-conv-verify-", dir=base) as tmp:
            output = Path(tmp) / "report.json"
            env = dict(__import__("os").environ)
            env["PYTHONDONTWRITEBYTECODE"] = "1"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "verify.py"),
                    "--arms",
                    "direct",
                    "--output",
                    str(output),
                ],
                capture_output=True,
                text=True,
                timeout=180,
                env=env,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            text = output.read_text()
            report = json.loads(text)
            self.assertEqual(verify.validate_report(report), [])
            assert_sanitized(self, text)
            self.assertNotIn(str(output), text)
            self.assertEqual(report["arms_executed"], ["direct"])
            self.assertFalse(report["comparison_complete"])
            self.assertTrue(report["all_requested_arms_completed"])
            arm = report["arms"]["direct"]
            self.assertFalse(arm["selector_used"])
            self.assertEqual(arm["selector_flags"], [])
            self.assertEqual(arm["provider_requests_total"], 3)
            self.assertIsNone(arm["stats_totals"])
            turns = arm["turns"]
            self.assertEqual(len(turns), 3)
            for index, turn in enumerate(turns, 1):
                self.assertEqual(turn["turn"], index)
                self.assertEqual(turn["exit_status"], 0)
                self.assertTrue(turn["clean_exit"])
                self.assertTrue(turn["stdout_matches_expected"])
                self.assertEqual(
                    turn["stdout_sha256"],
                    verify.probe.sha256_bytes(verify.EXPECTED_STDOUT[index - 1]),
                )
                self.assertEqual(turn["stdout_bytes"], 25)
                self.assertEqual(turn["stderr_residual_bytes"], 0)
                self.assertIsNone(turn["selection"])
                self.assertIsNone(turn["stats"])
                request = turn["request"]
                self.assertEqual(request["request_count_this_turn"], 1)
                self.assertEqual(request["messages"], 2 * index - 1)
                self.assertEqual(
                    request["prompt_markers_present"], list(range(1, index + 1))
                )
                self.assertEqual(
                    request["reply_markers_present"], list(range(1, index))
                )
                self.assertTrue(request["linked_history_complete"])
                self.assertEqual(request["tool_use_blocks"], 0)
                self.assertEqual(request["tool_result_blocks"], 0)
                self.assertEqual(request["auth_headers"], [])
                proof = turn["proc_proof"]
                self.assertEqual(proof["process_count"], 1)
                self.assertEqual(proof["exe_basenames"], ["ozma-js"])
                self.assertTrue(proof["all_executables_same_as_ozma_js"])
                self.assertTrue(proof["all_exe_hashes_match_ozma_js"])
                self.assertTrue(proof["libnode_mapped"])
                self.assertEqual(proof["native_copilot_mappings"], 0)
                self.assertFalse(proof["external_copilot_binary_seen"])
                maps = turn["process_maps"]
                self.assertFalse(maps["addon_mapped"])
                self.assertFalse(maps["preload_required_arg_present"])
                self.assertFalse(maps["optimize_for_size_arg_present"])
                self.assertTrue(maps["entry_arg_present"])
                self.assertFalse(maps["permission_grant_flags_present"])
                self.assertTrue(turn["workdir_unchanged"])
            state = arm["state"]
            self.assertTrue(state["home_initially_empty"])
            self.assertTrue(state["work_initially_empty"])
            self.assertTrue(state["disposable_cleaned"])
            self.assertFalse(state["trusted_folder_persisted"])
            self.assertTrue(state["workdir_unchanged"])
            self.assertFalse(state["login_prompt_seen"])
            self.assertFalse(state["credentials_in_child_env"])
            self.assertFalse(state["permission_grants_passed"])
            self.assertTrue(state["log_markers"]["offline_mode_logged"])
            self.assertTrue(
                state["log_markers"]["custom_provider_anthropic_logged"]
            )
            self.assertFalse(state["log_markers"]["github_login_logged"])
            self.assertTrue(report["package"]["unchanged"])
            self.assertTrue(report["artifacts"]["host"]["unchanged"])
            self.assertTrue(report["artifacts"]["preload"]["unchanged"])
            self.assertTrue(report["artifacts"]["addon"]["unchanged"])
            self.assertEqual(report["issues"], [])


    @unittest.skipUnless(
        ENGINE24_HOST.is_file()
        and (PACKAGE_ROOT / "npm-loader.js").is_file(),
        "embedded Node 24 host or pinned package missing",
    )
    def test_direct_loader_three_linked_prompts_end_to_end(self):
        base = "/tmp/opencode" if Path("/tmp/opencode").is_dir() else None
        with tempfile.TemporaryDirectory(prefix="ozma-loader-verify-", dir=base) as tmp:
            output = Path(tmp) / "loader-report.json"
            env = dict(__import__("os").environ)
            env["PYTHONDONTWRITEBYTECODE"] = "1"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(HERE / "verify.py"),
                    "--host",
                    str(ENGINE24_HOST),
                    "--entry",
                    str(PACKAGE_ROOT / "npm-loader.js"),
                    "--arms",
                    "direct",
                    "--output",
                    str(output),
                ],
                capture_output=True,
                text=True,
                timeout=180,
                env=env,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            text = output.read_text()
            report = json.loads(text)
            self.assertEqual(verify.validate_report(report), [])
            assert_sanitized(self, text)
            self.assertEqual(report["entry"]["file"], "npm-loader.js")
            self.assertEqual(report["entry"]["kind"], "loader")
            self.assertGreaterEqual(report["host_runtime"]["node_major"], 24)
            self.assertEqual(report["native_executable_guard"]["optional_platform_packages_present"], [])
            self.assertFalse(report["native_executable_guard"]["native_executable_permitted"])
            self.assertTrue(report["arms"]["direct"]["state"]["clean_env"])
            self.assertEqual(report["arms"]["direct"]["provider_requests_total"], 3)
            for turn in report["arms"]["direct"]["turns"]:
                self.assertEqual(turn["exit_status"], 0)
                self.assertTrue(turn["stdout_matches_expected"])
                self.assertEqual(
                    turn["proc_proof"]["libnode_basenames"], ["libnode.so.137"]
                )
                self.assertFalse(turn["proc_proof"]["external_copilot_binary_seen"])
                self.assertFalse(turn["process_maps"]["native_executable_cmdline_seen"])
                self.assertIsNone(turn["stats"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
