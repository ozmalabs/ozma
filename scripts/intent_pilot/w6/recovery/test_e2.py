"""Tests for the W6 E2 recovery harness, policy model and saved report."""

from __future__ import annotations

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import urllib.error
import urllib.request

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from e2_common import (  # noqa: E402
    CONTENT_MARKER,
    DRAFT_MARKER,
    INDEX_HTML,
    REPORT_PATH,
    RESULTS_DIR,
    RUST_BINARY,
    SECRET_MARKER,
    W6_COMPONENT_PATHS,
    digest_bytes,
    sanitize_text,
    scan_artifacts,
    seed_markers_present,
    snapshot_expected,
)
from e2_server import Reply, RunningServer  # noqa: E402


class ServerTests(unittest.TestCase):
    def test_unmodified_w6_and_independent_request_log(self):
        with RunningServer() as server:
            origin = f"http://127.0.0.1:{server.server_port}"
            with urllib.request.urlopen(origin + "/", timeout=4) as response:
                body = response.read()
                self.assertEqual(response.status, 200)
                self.assertEqual(body, INDEX_HTML.read_bytes())
                self.assertIsNotNone(response.headers.get("X-E2-Secret"))
            for path in W6_COMPONENT_PATHS:
                with urllib.request.urlopen(origin + path, timeout=4) as response:
                    self.assertEqual(response.read(), (HERE.parent.parent / path.lstrip("/")).read_bytes())
            with urllib.request.urlopen(origin + "/history?channel=a", timeout=4) as response:
                payload = json.loads(response.read())
                self.assertEqual(payload["tenant"], "demo")
                self.assertEqual([row["id"] for row in payload["rows"]], [3, 4])
            self.assertEqual(
                [record["target"] for record in server.log],
                ["/", *W6_COMPONENT_PATHS, "/history?channel=a"],
            )
            self.assertTrue(all(record["method"] == "GET" for record in server.log))
            self.assertEqual(server.post_count, 0)

    def test_loopback_fault_returns_exact_server_count(self):
        with RunningServer() as server:
            origin = f"http://127.0.0.1:{server.server_port}"
            valid = json.dumps({
                "tenant": "demo", "channel": "a", "seq": 0,
                "rows": [{"id": 3, "revision": 1, "author": "Ada", "text": "a-3"}],
                "next": None,
            })
            server.interceptor = (
                lambda handler, record: Reply(
                    status=429, body=valid, content_type="application/json",
                    label="throttled",
                )
                if record["target"] == "/history?channel=a" else None
            )
            with self.assertRaises(urllib.error.HTTPError) as caught:
                urllib.request.urlopen(origin + "/history?channel=a", timeout=4)
            self.assertEqual(caught.exception.code, 429)
            self.assertEqual(server.targets(), ["/history?channel=a"])
            self.assertEqual(server.log[0]["fault_label"], "throttled")
            self.assertEqual(server.post_count, 0)


class SanitizerTests(unittest.TestCase):
    def test_markers_redacted_and_scan_detects_literals(self):
        raw = f"secret={SECRET_MARKER} content={CONTENT_MARKER} draft={DRAFT_MARKER} Bearer abc.def"
        cleaned = sanitize_text(raw)
        self.assertEqual(seed_markers_present(cleaned), [])
        self.assertIn("[redacted-secret-marker]", cleaned)
        self.assertIn("Bearer [redacted]", cleaned)
        temp_root = Path("/tmp/opencode")
        temp_root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=temp_root) as tmp:
            path = Path(tmp) / "artifact.txt"
            path.write_text(f"leaked {CONTENT_MARKER}", encoding="utf-8")
            bad = scan_artifacts([Path(tmp)])
            self.assertFalse(bad["passed"])
            self.assertEqual(bad["found"][0]["markers"], ["content"])
            path.write_text("clean", encoding="utf-8")
            good = scan_artifacts([Path(tmp)])
            self.assertTrue(good["passed"])


class RustPolicyTests(unittest.TestCase):
    def test_policy_crate_tests_and_scenarios(self):
        crate = HERE / "rust_policy"
        tests = subprocess.run(
            ["cargo", "test", "--offline", "--quiet"],
            cwd=str(crate), capture_output=True, text=True, timeout=120,
        )
        self.assertEqual(tests.returncode, 0, tests.stderr[-2000:])
        binary = crate / "target" / "release" / "w6-recovery-policy"
        if not binary.exists():
            build = subprocess.run(
                ["cargo", "build", "--offline", "--release"],
                cwd=str(crate), capture_output=True, text=True, timeout=120,
            )
            self.assertEqual(build.returncode, 0, build.stderr[-2000:])
        result = subprocess.run([str(binary)], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        policy = json.loads(result.stdout)
        self.assertTrue(policy["passed"])
        self.assertEqual(policy["policy_version"], "w6-recovery-policy-v1")
        names = {case["name"] for case in policy["cases"]}
        for required in (
            "view.reorder_identical_labels",
            "view.delete_selected_row",
            "view.remount",
            "view.duplicate_cursor",
            "view.generation_gap",
            "session.switch_tenant",
            "session.logout",
            "session.revoke",
            "session.disable",
            "error.classify_states",
            "b2.pressure_dirty_edit",
            "b2.crash_restore_success",
            "b2.crash_restore_failure",
            "b2.bfcache_restore_success",
            "b2.handoff_verified_target",
            "b2.handoff_safe_shell",
            "b2.no_replayed_input_or_post",
        ):
            self.assertIn(required, names)
        for case in policy["cases"]:
            self.assertTrue(case["passed"], case["name"])
            self.assertTrue(all(case["checks"].values()), case["name"])


class ActualCliTests(unittest.TestCase):
    def test_both_modes_match_fixture_and_reject_redirect_without_follow(self):
        with RunningServer() as server:
            port = str(server.server_port)
            expected = snapshot_expected()
            for mode in ("native", "package"):
                server.reset_log()
                result = subprocess.run(
                    [str(RUST_BINARY), "--mode", mode, "--port", port],
                    capture_output=True, text=True, timeout=8,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout), expected)
                self.assertEqual(
                    [record["target"] for record in server.log],
                    [
                        "/history?channel=a",
                        "/history?channel=a&cursor=older",
                        "/events?channel=a&after=0",
                        "/history?channel=b",
                    ],
                )
                self.assertTrue(all(record["method"] == "GET" for record in server.log))
            for mode in ("native", "package"):
                server.reset_log()
                valid = json.dumps({
                    "tenant": "demo", "channel": "a", "seq": 0,
                    "rows": [], "next": None,
                })
                server.interceptor = (
                    lambda handler, record, body=valid: Reply(
                        status=302, body=body,
                        headers={"Location": "/redirect-target"},
                        label="redirect",
                    )
                    if record["target"] == "/history?channel=a" else None
                )
                result = subprocess.run(
                    [str(RUST_BINARY), "--mode", mode, "--port", port],
                    capture_output=True, text=True, timeout=8,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout.strip(), "")
                self.assertEqual(
                    [record["target"] for record in server.log],
                    ["/history?channel=a"],
                )
                self.assertNotIn("/redirect-target", server.targets())


class SavedReportTests(unittest.TestCase):
    def test_report_covers_all_rows_and_is_sanitized(self):
        self.assertTrue(REPORT_PATH.exists(), "run run_e2.py before report tests")
        raw_text = REPORT_PATH.read_text(encoding="utf-8")
        self.assertEqual(seed_markers_present(raw_text), [])
        report = json.loads(raw_text)
        self.assertEqual(report["schema"], "ozma.w6.e2-recovery-report.v1")
        for row in ("1", "2", "3", "4", "5"):
            self.assertTrue(report["rows"][row]["covered"], row)
            self.assertTrue(report["rows"][row]["cases"], row)
        kinds = {
            "actual_rust_cli", "actual_w6_browser",
            "recovery_harness_browser", "rust_policy_model",
        }
        self.assertTrue(all(case["evidence_kind"] in kinds for case in report["cases"]))
        for case in report["cases"]:
            if case["evidence_kind"] in ("actual_rust_cli", "recovery_harness_browser", "rust_policy_model"):
                self.assertTrue(case["passed"], f"{case['case']}: {case['checks']}")
            if not case["passed"]:
                self.assertEqual(case["evidence_kind"], "actual_w6_browser", case["case"])
        derived_failures = [
            {
                "row": case["row"],
                "case": case["case"],
                "failed_checks": [key for key, value in case["checks"].items() if not value],
            }
            for case in report["cases"] if not case["passed"]
        ]
        self.assertEqual(report["failures"], derived_failures)
        summary = report["summary"]
        self.assertEqual(summary["cases_total"], len(report["cases"]))
        self.assertEqual(
            summary["cases_passed"] + summary["cases_failed"],
            summary["cases_total"],
        )
        self.assertTrue(summary["promotion_blocked"])
        self.assertTrue(report["integration_gaps"])
        self.assertTrue(any("interactive view" in gap for gap in report["integration_gaps"]))
        scan = report["artifact_scan"]
        self.assertTrue(scan["passed"])
        self.assertEqual(scan["report_markers_found"], [])
        self.assertTrue(scan["report_sanitized"])
        disk_scan = scan_artifacts([RESULTS_DIR])
        self.assertTrue(disk_scan["passed"], disk_scan["found"])


if __name__ == "__main__":
    unittest.main()
