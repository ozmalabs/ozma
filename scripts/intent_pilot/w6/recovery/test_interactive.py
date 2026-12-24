"""Validate the sanitized interactive w6-view report and L0 report integrity."""

from __future__ import annotations

import json
from pathlib import Path
import sys
import unittest

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from e2_common import RESULTS_DIR, digest_bytes, seed_markers_present, scan_artifacts  # noqa: E402

INTERACTIVE_REPORT = RESULTS_DIR / "interactive-report.json"
L0_REPORT = RESULTS_DIR / "e2-report.json"


class InteractiveReportTests(unittest.TestCase):
    def test_report_scope_modes_and_sanitization(self):
        self.assertTrue(INTERACTIVE_REPORT.exists(), "run interactive.py first")
        raw = INTERACTIVE_REPORT.read_text(encoding="utf-8")
        self.assertEqual(seed_markers_present(raw), [])
        report = json.loads(raw)
        self.assertEqual(report["schema"], "ozma.w6.e2-interactive-report.v1")
        self.assertEqual(report["modes"], ["native", "package"])
        self.assertEqual(report["scope"]["evidence_kind"], "actual_w6_view_binary_xvfb")
        self.assertIn("not a browser L0 run", report["scope"]["not_tested"])
        names = [
            "restore_handoff_subsequent", "disable_restore_subsequent",
            "failure_response_open", "failure_response_events", "duplicate_cursor",
            "sequence_gap", "malformed_json", "malformed_shape", "oversized",
            "restore_failure_then_fresh", "delayed_disable_restore",
        ]
        for mode in ("native", "package"):
            for name in names:
                matching = [
                    case for case in report["cases"]
                    if case["mode"] == mode and case["case"] == name
                ]
                self.assertEqual(len(matching), 1, (mode, name))
                case = matching[0]
                self.assertEqual(case["evidence_kind"], "actual_w6_view_binary_xvfb")
                self.assertTrue(case["passed"], f"{mode}/{name}: {case['checks']}")
        summary = report["summary"]
        self.assertEqual(summary["cases_total"], len(report["cases"]))
        self.assertEqual(summary["cases_passed"], summary["cases_total"])
        self.assertEqual(summary["cases_failed"], 0)
        self.assertFalse(summary["promotion_blocked"])
        self.assertEqual(report["failures"], [])

        l0_bytes = L0_REPORT.read_bytes()
        l0_sha = digest_bytes(l0_bytes)
        self.assertEqual(report["l0_report_integrity"]["sha256_after"], l0_sha)
        self.assertEqual(report["l0_report_integrity"]["sha256_before"], l0_sha)
        self.assertTrue(report["l0_report_integrity"]["unchanged"])
        l0 = json.loads(l0_bytes)
        self.assertEqual(l0["summary"]["cases_failed"], 15)
        self.assertEqual(len(l0["failures"]), 15)

        scan = report["artifact_scan"]
        self.assertTrue(scan["passed"])
        self.assertEqual(scan["report_markers_found"], [])
        self.assertTrue(scan["report_sanitized"])
        disk_scan = scan_artifacts([RESULTS_DIR])
        self.assertTrue(disk_scan["passed"], disk_scan["found"])


if __name__ == "__main__":
    unittest.main()
