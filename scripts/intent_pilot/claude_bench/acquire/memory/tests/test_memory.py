#!/usr/bin/env python3
"""Unit and evidence checks for the E7/E9 memory experiment."""

from __future__ import annotations

import hashlib
import json
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(ROOT))

import run

SAMPLE_SMAPS = """\
1000-2000 r--s 00000000 08:01 123 /tmp/pk/a.pack
Size:                 8 kB
Rss:                  8 kB
Pss:                  2 kB
Shared_Clean:         8 kB
Shared_Dirty:         0 kB
Private_Clean:        0 kB
Private_Dirty:        0 kB
Referenced:           8 kB
2000-3000 r--p 00000000 08:01 456 /tmp/pk/b.pack
Size:                12 kB
Rss:                 12 kB
Pss:                 12 kB
Shared_Clean:         0 kB
Shared_Dirty:         0 kB
Private_Clean:       12 kB
Private_Dirty:        0 kB
Referenced:          12 kB
3000-4000 rw-p 00000000 00:00 0
Size:                 4 kB
Rss:                  4 kB
"""


class SmapsTests(unittest.TestCase):
    def test_selects_only_pack_vmas_and_sums(self) -> None:
        result = run.parse_smaps_text(SAMPLE_SMAPS, ["/tmp/pk/a.pack", "/tmp/pk/b.pack"])
        self.assertEqual(result["vma_count"], 2)
        self.assertEqual(result["totals"]["size_kib"], 20)
        self.assertEqual(result["totals"]["rss_kib"], 20)
        self.assertEqual(result["totals"]["pss_kib"], 14)
        self.assertEqual(result["totals"]["shared_clean_kib"], 8)
        self.assertEqual(result["totals"]["private_clean_kib"], 12)
        self.assertEqual(result["perms"], ["r--p", "r--s"])

    def test_ignores_unmatched_and_parses_rollup(self) -> None:
        result = run.parse_smaps_text(SAMPLE_SMAPS, ["/tmp/pk/missing.pack"])
        self.assertEqual(result["vma_count"], 0)
        self.assertEqual(result["totals"]["pss_kib"], 0)
        rollup = run.parse_smaps_rollup_text(
            "Rss: 100 kB\nPss: 60 kB\nShared_Clean: 40 kB\nPrivate_Dirty: 5 kB\n"
        )
        self.assertEqual(rollup["rss_kib"], 100)
        self.assertEqual(rollup["pss_kib"], 60)
        self.assertEqual(rollup["shared_clean_kib"], 40)


class PackFramingTests(unittest.TestCase):
    def test_build_pack_is_checksum_addressed(self) -> None:
        files = [("mods/x/a.ts", b"let a = 1;\n"), ("mods/x/b.json", b"{}\n")]
        meta, pack_bytes = run.build_pack("x", files)
        self.assertEqual(pack_bytes[:8], run.MAGIC)
        self.assertEqual(meta["filename"], f"{meta['sha256']}.pack")
        self.assertEqual(meta["file_count"], 2)
        self.assertEqual(meta["file_bytes"], 11 + 3)
        self.assertEqual(meta["payload_bytes"], len(pack_bytes) - run.HEADER_LEN)
        self.assertEqual(
            hashlib.sha256(pack_bytes[run.HEADER_LEN :]).hexdigest(), meta["sha256"]
        )
        self.assertEqual(hashlib.sha256(pack_bytes).hexdigest(), meta["file_sha256"])

    def test_expected_mapped_kib_rounds_to_pages(self) -> None:
        meta = [{"pack_bytes": 4096}, {"pack_bytes": 4097}, {"pack_bytes": 1}]
        self.assertEqual(run.expected_mapped_kib(meta), 4 + 8 + 4)


class ReportInvariantTests(unittest.TestCase):
    def test_report_invariants(self) -> None:
        report_path = ROOT / "evidence" / "report.json"
        if not report_path.is_file():
            self.skipTest("evidence/report.json not generated yet")
        report = json.loads(report_path.read_text())
        self.assertEqual(report["schema"], run.SCHEMA)
        self.assertTrue(report["all_checks_ok"])
        self.assertTrue(all(report["checks"].values()), report["checks"])
        self.assertNotIn("_meta_by_filename", report)
        self.assertTrue(report["upstream"]["clean_before"])
        self.assertTrue(report["upstream"]["clean_after"])

        comp = report["comparison"]
        apps = report["config"]["apps"]
        self.assertGreaterEqual(apps, 2)
        self.assertEqual(comp["apps"], apps)
        self.assertGreater(comp["private_sum_pss_kib"], comp["shared_sum_pss_kib"])
        self.assertGreaterEqual(comp["private_to_shared_pss_ratio"], 0.75 * apps)
        self.assertGreater(comp["pss_saving_kib"], 0)
        self.assertGreaterEqual(comp["pss_saving_percent"], 50.0)
        self.assertEqual(comp["expected_private_sum_pss_kib"], comp["expected_shared_sum_pss_kib"] * apps)

        for arm_name in ("shared", "private"):
            arm = report["arms"][arm_name]
            timing = arm["timings"]
            self.assertGreater(timing["startup_wall_ms"], 0)
            self.assertGreater(timing["startup_ms_median"], 0)
            self.assertGreater(timing["repeat_ms_median"], 0)
            self.assertEqual(timing["repeat_cycles_total"], apps * report["config"]["repeats"])
            self.assertEqual(len(arm["apps"]), apps)
            for app in arm["apps"]:
                self.assertTrue(app["pid_matches"])
                self.assertTrue(app["repeat_verify_ok"])
                self.assertEqual(len(app["repeat_ms"]), report["config"]["repeats"])
                self.assertEqual(app["state_counter"], report["config"]["repeats"] + 2)
                self.assertEqual(len(app["packs"]), report["packs"]["pack_count"])
                for pack in app["packs"]:
                    self.assertTrue(pack["immutable"])
                    self.assertTrue(pack["write_blocked"])
            startup_apps = arm["snapshots"]["startup"]["apps"]
            self.assertTrue(all(item["alive"] for item in startup_apps))
            self.assertTrue(
                all(item["vma_count"] == item["expected_pack_count"] for item in startup_apps)
            )

        drift = report["drift"]
        for arm_name in ("shared", "private"):
            self.assertTrue(drift[arm_name]["ok"])
            self.assertLessEqual(
                abs(drift[arm_name]["delta_kib"]["pss_kib"]),
                drift[arm_name]["tolerance_kib"],
            )
            self.assertTrue(drift[arm_name]["vma_counts_stable"])
            self.assertTrue(drift[arm_name]["sizes_stable"])

        negative = report["negative_controls"]
        self.assertTrue(negative["baseline_valid_verify"]["ok"])
        self.assertTrue(negative["all_rejected"])
        names = {item["name"] for item in negative["controls"]}
        self.assertEqual(
            names,
            {
                "tampered_content",
                "wrong_filename_digest",
                "truncated_pack",
                "writable_pack",
                "wrong_expected_digest",
            },
        )
        self.assertTrue(negative["immutable_write_probe"]["write_blocked"])

        inode = report["inode_identity"]
        self.assertTrue(inode["ok"])
        self.assertTrue(inode["all_private_distinct_inodes"])
        self.assertEqual(
            inode["private_copy_count"],
            apps * report["packs"]["pack_count"],
        )
        self.assertEqual(
            inode["private_unique_inode_count"], inode["private_copy_count"]
        )
        self.assertTrue(report["state_isolation"]["shared"]["all_ok"])
        self.assertTrue(report["state_isolation"]["private"]["all_ok"])
        self.assertTrue(report["immutable_packs"]["shared"]["all_ok"])
        self.assertTrue(report["immutable_packs"]["private"]["all_ok"])
        self.assertEqual(
            report["immutable_packs"]["shared"]["checked_files"],
            report["packs"]["pack_count"],
        )
        self.assertEqual(
            report["immutable_packs"]["private"]["checked_files"],
            apps * report["packs"]["pack_count"],
        )

        manifest_path = ROOT / "evidence" / "packs.json"
        self.assertTrue(manifest_path.is_file())
        self.assertEqual(run.sha256_file(manifest_path), report["packs"]["manifest_sha256"])
        manifest = json.loads(manifest_path.read_text())
        self.assertEqual(len(manifest["packs"]), report["packs"]["pack_count"])
        self.assertEqual(
            sum(item["file_count"] for item in manifest["packs"]),
            report["packs"]["total_files"],
        )
        self.assertEqual(
            sum(item["payload_bytes"] for item in manifest["packs"]),
            report["packs"]["total_payload_bytes"],
        )
        report_md = (ROOT / "REPORT.md").read_text()
        self.assertIn("shared physical memory", report_md)
        self.assertIn("Negative drift/tamper controls", report_md)


class TempPackSmokeTests(unittest.TestCase):
    def test_write_and_sha(self) -> None:
        with tempfile.TemporaryDirectory(dir="/tmp/opencode") as tmp:
            path = Path(tmp) / "x.pack"
            run.write_fresh_file(path, b"abc", 0o444)
            self.assertEqual(run.sha256_file(path), hashlib.sha256(b"abc").hexdigest())
            self.assertEqual(path.stat().st_mode & 0o222, 0)


if __name__ == "__main__":
    unittest.main()
