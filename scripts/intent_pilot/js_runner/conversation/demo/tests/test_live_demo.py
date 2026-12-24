#!/usr/bin/env python3
"""Live isolated host-only/selector validation for the chat demo.

Runs automatically when either of these is available:
  * OZMA_DEMO_TEST_OUT=DIR pointing at a full build.sh layout (selector mode)
  * the private Node-24 prebuilt host, dispatch artifacts and pinned Copilot
    package under /tmp/opencode (explicit host-only mode)

Otherwise the class skips so offline unit tests remain portable.  Every live
run uses the demo's own unshare -Urn, disposable HOME/work, fixed prompt and
loopback synthetic provider.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

TESTS_DIR = Path(__file__).resolve().parent
DEMO_DIR = TESTS_DIR.parent
JS_RUNNER = DEMO_DIR.parent.parent
DEMO_PY = DEMO_DIR / "demo.py"


class LiveDemoTests(unittest.TestCase):
    maxDiff = None

    @classmethod
    def setUpClass(cls):
        if sys.platform != "linux" or os.uname().machine != "x86_64":
            raise unittest.SkipTest("live demo requires Linux x86-64")
        out_env = os.environ.get("OZMA_DEMO_TEST_OUT")
        if out_env:
            out = Path(out_env).resolve()
            if not (out / "ozma-chat-run").is_file():
                raise unittest.SkipTest(f"OZMA_DEMO_TEST_OUT lacks ozma-chat-run: {out}")
            cls.mode = "selector"
            cls.out = out
            cls.host = cls.preload = cls.addon = cls.package_dir = None
        else:
            host = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")
            preload = JS_RUNNER / "dispatch/preload.cjs"
            addon = JS_RUNNER / "dispatch/target/release/libozma_dispatch.so"
            package_dir = Path(
                "/tmp/opencode/ozma-js-newer/node_modules/@github/copilot"
            )
            prerequisites = (host, preload, addon, package_dir / "npm-loader.js")
            if not all(path.is_file() for path in prerequisites) or not os.access(
                host, os.X_OK
            ):
                raise unittest.SkipTest(
                    "no OZMA_DEMO_TEST_OUT layout or /tmp/opencode engine24 prebuild"
                )
            cls.mode = "host-only"
            cls.out = None
            cls.host = host
            cls.preload = preload
            cls.addon = addon
            cls.package_dir = package_dir

    def run_case(self, label, *, direct=False, disable=False, low_memory=False):
        with tempfile.TemporaryDirectory(prefix=f"ozma-demo-live-{label}-") as raw:
            report_path = Path(raw) / "report.json"
            command = [
                sys.executable,
                str(DEMO_PY),
                "run",
                "--report",
                str(report_path),
            ]
            if self.mode == "selector":
                command += ["--out", str(self.out)]
            else:
                entry = self.package_dir / ("index.js" if direct else "npm-loader.js")
                command += [
                    "--host-only",
                    "--host",
                    str(self.host),
                    "--preload",
                    str(self.preload),
                    "--addon",
                    str(self.addon),
                    "--entry",
                    str(entry),
                ]
            if direct:
                command.append("--direct-entry")
            if disable:
                command.append("--disable")
            if low_memory:
                command.append("--low-memory")
            proc = subprocess.run(
                command,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=180,
            )
            self.assertEqual(
                proc.returncode,
                0,
                f"{label}: exit {proc.returncode}\n"
                f"stdout={proc.stdout!r}\nstderr={proc.stderr[-3000:]!r}",
            )
            self.assertEqual(proc.stdout, b"OK\n\n", label)
            report = json.loads(report_path.read_text(encoding="utf-8"))
        self.assertTrue(report["ok"], label)
        self.assertEqual(report["mode"], self.mode, label)
        self.assertEqual(report["entry"]["kind"], "direct" if direct else "loader")
        self.assertEqual(report["entry"]["basename"], "index.js" if direct else "npm-loader.js")
        self.assertFalse(report["flags"]["disable"] and not disable)
        self.assertEqual(report["flags"]["disable"], disable)
        self.assertEqual(report["flags"]["low_memory"], low_memory)
        self.assertEqual(report["network"]["interfaces"], ["lo"])
        self.assertFalse(report["network"]["default_route_present"])
        self.assertEqual(report["network"]["external_connect"], "denied")
        self.assertEqual(report["credentials"]["request_auth_headers"], [])
        self.assertEqual(report["credentials"]["sensitive_request_headers"], [])
        self.assertEqual(report["credentials"]["credential_env"], [])
        self.assertEqual(len(report["provider"]["requests"]), 1)
        self.assertEqual(report["provider"]["requests"][0]["auth_headers"], [])
        self.assertEqual(report["runtime"]["libnode_basename"], "libnode.so.137")
        proof = report["proc_proof"]
        self.assertEqual(proof["process_count"], 1)
        self.assertEqual(proof["exe_basenames"], ["ozma-js"])
        self.assertTrue(proof["all_exe_hashes_match_ozma_js"])
        self.assertEqual(proof["libnode_basenames"], ["libnode.so.137"])
        self.assertFalse(proof["external_copilot_binary_seen"])
        self.assertEqual(proof["native_copilot_mappings"], 0)
        entry_proof = report["entry_argument_proof"]
        self.assertEqual(entry_proof["process_count"], 1)
        self.assertTrue(entry_proof["all_entries_match_expected"])
        self.assertEqual(
            entry_proof["all_low_memory_flags_match"],
            low_memory,
        )
        self.assertTrue(report["package"]["unchanged"])
        self.assertTrue(report["disposable_cleaned"])
        self.assertFalse(report["home_state"]["trusted_folder_persisted"])
        self.assertTrue(report["home_state"]["workdir_unchanged"])
        if disable:
            self.assertIsNone(report["stats"])
        else:
            self.assertIsNotNone(report["stats"])
            self.assertGreater(report["stats"]["native_calls"], 0)
            self.assertGreater(report["stats"]["peak_scratch_bytes"], 0)
        if self.mode == "selector":
            self.assertEqual(
                report["selection"],
                {"selected": not disable, "reason": "disabled" if disable else "selected"},
            )
        else:
            self.assertIsNone(report["selection"])
        return report

    def test_default_loader_enabled(self):
        report = self.run_case("loader-enabled")
        self.assertGreater(report["stats"]["native_calls"], 0)

    def test_loader_disabled_low_memory(self):
        self.run_case("loader-disabled-lowmem", disable=True, low_memory=True)

    def test_direct_entry_enabled(self):
        report = self.run_case("direct-enabled", direct=True)
        self.assertGreater(report["stats"]["native_calls"], 0)

    def test_direct_entry_disabled_low_memory(self):
        self.run_case(
            "direct-disabled-lowmem", direct=True, disable=True, low_memory=True
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
