#!/usr/bin/env python3
"""Offline unit tests for the self-contained chat demo."""

from __future__ import annotations

import argparse
import base64
import hashlib
import io
import json
import os
import shutil
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True

TESTS_DIR = Path(__file__).resolve().parent
DEMO_DIR = TESTS_DIR.parent
sys.path.insert(0, str(DEMO_DIR))

import demo  # noqa: E402


def sri512(data: bytes) -> str:
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode("ascii")


def make_paths(root: Path) -> dict[str, str]:
    host = root / "ozma-js"
    preload = root / "preload.cjs"
    addon = root / "libozma_dispatch.so"
    entry = root / "node_modules/@github/copilot/npm-loader.js"
    runner = root / "ozma-chat-run"
    for path in (host, preload, addon, runner):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("mock\n", encoding="utf-8")
    host.chmod(0o755)
    runner.chmod(0o755)
    entry.parent.mkdir(parents=True, exist_ok=True)
    entry.write_text("mock loader\n", encoding="utf-8")
    direct = entry.parent / "index.js"
    direct.write_text("mock index\n", encoding="utf-8")
    return {
        "host": str(host),
        "preload": str(preload),
        "addon": str(addon),
        "entry": str(entry),
        "entry_loader": str(entry),
        "entry_direct": str(direct),
        "runner": str(runner),
    }


class LockfileAndHashTests(unittest.TestCase):
    def test_shipped_lockfile_pins_exact(self):
        entries = demo.load_pinned_packages()
        self.assertEqual(
            [entry["key"] for entry in entries],
            sorted(demo.EXPECTED_LOCK_PINS),
        )
        for entry in entries:
            pin = demo.EXPECTED_LOCK_PINS[entry["key"]]
            self.assertEqual(entry["integrity"], pin["integrity"])
            self.assertEqual(entry["resolved"], pin["resolved"])
            self.assertEqual(entry["version"], pin["version"])

    def test_lockfile_rejects_altered_integrity_and_root(self):
        original = json.loads(demo.DEFAULT_LOCKFILE.read_text(encoding="utf-8"))
        with tempfile.TemporaryDirectory(prefix="ozma-demo-lock-") as raw:
            root = Path(raw)
            changed = json.loads(json.dumps(original))
            changed["packages"]["node_modules/@github/copilot"]["integrity"] = (
                "sha512-" + base64.b64encode(b"\0" * 64).decode("ascii")
            )
            path = root / "bad-integrity.json"
            path.write_text(json.dumps(changed), encoding="utf-8")
            with self.assertRaises(demo.DemoError):
                demo.load_pinned_packages(path)

            changed = json.loads(json.dumps(original))
            changed["packages"][""]["dependencies"]["@github/copilot"] = "^1.0.63"
            path = root / "bad-root.json"
            path.write_text(json.dumps(changed), encoding="utf-8")
            with self.assertRaises(demo.DemoError):
                demo.load_pinned_packages(path)

            changed = json.loads(json.dumps(original))
            changed["packages"]["node_modules/detect-libc"]["version"] = "9.9.9"
            path = root / "bad-version.json"
            path.write_text(json.dumps(changed), encoding="utf-8")
            with self.assertRaises(demo.DemoError):
                demo.load_pinned_packages(path)

            changed = json.loads(json.dumps(original))
            changed["packages"]["node_modules/extra"] = {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/extra/-/extra-1.0.0.tgz",
                "integrity": sri512(b"extra"),
            }
            path = root / "unexpected.json"
            path.write_text(json.dumps(changed), encoding="utf-8")
            with self.assertRaises(demo.DemoError):
                demo.load_pinned_packages(path)

            changed = json.loads(json.dumps(original))
            changed["packages"]["node_modules/@github/copilot"]["resolved"] = (
                "http://registry.npmjs.org/@github/copilot/-/copilot-1.0.63.tgz"
            )
            path = root / "bad-url.json"
            path.write_text(json.dumps(changed), encoding="utf-8")
            with self.assertRaises(demo.DemoError):
                demo.load_pinned_packages(path)

    def test_optional_lock_entries_are_skipped(self):
        original = json.loads(demo.DEFAULT_LOCKFILE.read_text(encoding="utf-8"))
        # Shipped optional native records are already present and ignored.
        optional = [
            key
            for key, value in original["packages"].items()
            if key and value.get("optional") is True
        ]
        self.assertTrue(optional)
        entries = demo.load_pinned_packages()
        keys = {entry["key"] for entry in entries}
        self.assertTrue(keys.isdisjoint(optional))

    def test_tarball_sri(self):
        data = b"pinned tarball bytes"
        with tempfile.TemporaryDirectory(prefix="ozma-demo-sri-") as raw:
            path = Path(raw) / "pkg.tgz"
            path.write_bytes(data)
            demo.verify_tarball_sri(path, sri512(data))
            with self.assertRaises(demo.DemoError):
                demo.verify_tarball_sri(path, sri512(b"other"))
            with self.assertRaises(demo.DemoError):
                demo.verify_tarball_sri(path, "sha1-deadbeef")


class OutputDirectoryTests(unittest.TestCase):
    def test_new_and_empty_dirs_accepted(self):
        with tempfile.TemporaryDirectory(prefix="ozma-demo-out-") as raw:
            root = Path(raw)
            new_dir = root / "new-out"
            resolved = demo.ensure_new_out(new_dir)
            self.assertTrue(new_dir.is_dir())
            self.assertEqual(resolved, new_dir.resolve())

            empty_dir = root / "empty-out"
            empty_dir.mkdir()
            self.assertEqual(demo.ensure_new_out(empty_dir), empty_dir.resolve())

    def test_nonempty_file_and_symlink_refused(self):
        with tempfile.TemporaryDirectory(prefix="ozma-demo-out-") as raw:
            root = Path(raw)
            nonempty = root / "nonempty"
            nonempty.mkdir()
            sentinel = nonempty / "keep.txt"
            sentinel.write_text("keep\n", encoding="utf-8")
            with self.assertRaises(demo.DemoError):
                demo.ensure_new_out(nonempty)
            self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep\n")

            existing_file = root / "file"
            existing_file.write_text("keep-file\n", encoding="utf-8")
            with self.assertRaises(demo.DemoError):
                demo.ensure_new_out(existing_file)
            self.assertEqual(existing_file.read_text(encoding="utf-8"), "keep-file\n")

            target = root / "target"
            target.mkdir()
            (target / "keep.txt").write_text("keep-target\n", encoding="utf-8")
            link = root / "link"
            link.symlink_to(target)
            with self.assertRaises(demo.DemoError):
                demo.ensure_new_out(link)
            self.assertTrue(link.is_symlink())
            self.assertEqual(
                (target / "keep.txt").read_text(encoding="utf-8"), "keep-target\n"
            )


class InvocationBuilderTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="ozma-demo-paths-")
        self.root = Path(self.temp.name)
        self.paths = make_paths(self.root)

    def tearDown(self):
        self.temp.cleanup()

    def test_selector_argv_shape_and_flags(self):
        argv = demo.build_selector_argv(self.paths, disable=False, low_memory=False)
        self.assertEqual(
            argv,
            [
                self.paths["runner"],
                "--host",
                self.paths["host"],
                "--preload",
                self.paths["preload"],
                "--addon",
                self.paths["addon"],
                "--stats",
                self.paths["entry"],
                *demo.FIXED_APP_ARGS,
            ],
        )
        disable = demo.build_selector_argv(self.paths, disable=True, low_memory=False)
        self.assertLess(disable.index("--disable"), disable.index(self.paths["entry"]))
        low = demo.build_selector_argv(self.paths, disable=True, low_memory=True)
        self.assertLess(low.index("--disable"), low.index("--low-memory"))
        self.assertLess(low.index("--low-memory"), low.index(self.paths["entry"]))
        self.assertNotIn("--optimize-for-size", low)

    def test_host_only_command_and_env(self):
        argv, env = demo.build_host_only_command(
            self.paths, disable=False, low_memory=False
        )
        self.assertEqual(
            argv,
            [
                self.paths["host"],
                "--require",
                self.paths["preload"],
                self.paths["entry"],
                *demo.FIXED_APP_ARGS,
            ],
        )
        entry = Path(self.paths["entry"])
        self.assertEqual(
            env,
            {
                "OZMA_JS_ENTRY": str(entry),
                "OZMA_JS_APP": str(entry.parent / "app.js"),
                "OZMA_JS_DISPATCH": "posix-path-v1",
                "OZMA_JS_ADDON": self.paths["addon"],
                "OZMA_JS_STATS": "1",
            },
        )
        disabled, disabled_env = demo.build_host_only_command(
            self.paths, disable=True, low_memory=False
        )
        self.assertEqual(
            disabled,
            [self.paths["host"], self.paths["entry"], *demo.FIXED_APP_ARGS],
        )
        self.assertNotIn("--require", disabled)
        self.assertEqual(disabled_env, {})

        low, _ = demo.build_host_only_command(
            self.paths, disable=False, low_memory=True
        )
        self.assertEqual(low[0], self.paths["host"])
        self.assertEqual(low[1], "--optimize-for-size")
        self.assertLess(low.index("--optimize-for-size"), low.index("--require"))
        low_disabled, _ = demo.build_host_only_command(
            self.paths, disable=True, low_memory=True
        )
        self.assertEqual(low_disabled[:3], [self.paths["host"], "--optimize-for-size", self.paths["entry"]])

    def test_explicit_paths_require_matching_entry_kind(self):
        args = argparse.Namespace(
            host=self.paths["host"],
            preload=self.paths["preload"],
            addon=self.paths["addon"],
            entry=self.paths["entry_loader"],
            direct_entry=False,
        )
        with mock.patch.object(demo, "verify_pinned_package_dir", return_value={}):
            resolved = demo.resolve_explicit_paths(args)
            self.assertEqual(resolved["entry"], self.paths["entry_loader"])
            self.assertEqual(
                resolved["app"],
                str((Path(self.paths["entry_loader"]).parent / "app.js").resolve()),
            )
            args.entry = self.paths["entry_direct"]
            args.direct_entry = True
            resolved = demo.resolve_explicit_paths(args)
            self.assertEqual(resolved["entry"], self.paths["entry_direct"])
            args.direct_entry = False
            with self.assertRaises(demo.DemoError):
                demo.resolve_explicit_paths(args)

        missing = argparse.Namespace(
            host=self.paths["host"],
            preload=self.paths["preload"],
            addon=self.paths["addon"],
            entry=None,
            direct_entry=False,
        )
        with self.assertRaises(demo.DemoError):
            demo.resolve_explicit_paths(missing)

        Path(self.paths["host"]).chmod(0o644)
        with mock.patch.object(demo, "verify_pinned_package_dir", return_value={}):
            with self.assertRaises(demo.DemoError):
                demo.resolve_explicit_paths(args)
        Path(self.paths["host"]).chmod(0o755)


class ValidationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="ozma-demo-validate-")
        self.root = Path(self.temp.name)
        self.paths = make_paths(self.root)
        self.network = {
            "interfaces": ["lo"],
            "default_route_present": False,
            "loopback_connect": "allowed",
            "external_connect": "denied",
            "credentials_in_child_env": False,
        }
        self.package = {
            "version": demo.COPILOT_VERSION,
            "commit": demo.COPILOT_COMMIT,
            "files": {},
            "tree_sha256": demo.COPILOT_TREE_SHA256,
            "file_count": demo.COPILOT_TREE_FILES,
        }
        self.entry = Path(self.paths["entry"]).resolve()
        self.preload = self.paths["preload"]

    def tearDown(self):
        self.temp.cleanup()

    def fake_session(
        self,
        *,
        auth_headers=None,
        selection_line=None,
        stats_line='OZMA_JS_STATS {"native_calls": 4, "fallback_calls": 0, "peak_scratch_bytes": 16}',
        disable=False,
        low_memory=False,
    ):
        auth_headers = auth_headers or []
        stderr_lines = []
        if selection_line:
            stderr_lines.append(selection_line)
        if stats_line and not disable:
            stderr_lines.append(stats_line)
        stderr = ("\n".join(stderr_lines) + ("\n" if stderr_lines else "")).encode()
        preloads = [None] if disable else [self.preload]
        return {
            "returncode": 0,
            "stdout": b"OK\n\n",
            "stderr": stderr,
            "requests": [
                {
                    "method": "POST",
                    "path": "/v1/messages",
                    "bytes": 100,
                    "model": demo.MODEL,
                    "stream": True,
                    "messages": 1,
                    "auth_headers": auth_headers,
                }
            ],
            "all_header_names": ["content-type", "host"],
            "sensitive_headers": [],
            "credential_env": [],
            "log_text": "Running in offline mode\nUsing custom provider: type=anthropic\n",
            "home_state": {
                "home_files_created": 1,
                "trusted_folder_persisted": False,
                "workdir_unchanged": True,
            },
            "proc_proof": {
                "sample_while_model_waiting": True,
                "process_count": 1,
                "exe_basenames": ["ozma-js"],
                "all_executables_same_as_ozma_js": True,
                "all_exe_hashes_match_ozma_js": True,
                "libnode_mapped": True,
                "libnode_basenames": ["libnode.so.137"],
                "external_copilot_binary_seen": False,
                "native_copilot_mappings": 0,
                "entry_script_basenames": ["preload.cjs"] if not disable else [self.entry.name],
            },
            "entry_argument_proof": {
                "process_count": 1,
                "entries": [str(self.entry)],
                "preloads": preloads,
                "all_entries_match_expected": True,
                "all_low_memory_flags_match": bool(low_memory),
                "any_low_memory_flag": bool(low_memory),
            },
            "disposable_cleaned": True,
            "package_tree_before": (demo.COPILOT_TREE_SHA256, demo.COPILOT_TREE_FILES),
            "package_tree_after": (demo.COPILOT_TREE_SHA256, demo.COPILOT_TREE_FILES),
        }

    def run_validation(self, session, *, mode="host-only", disable=False, low_memory=False, direct=False):
        paths = dict(self.paths)
        if direct:
            paths["entry"] = self.paths["entry_direct"]
        with mock.patch.object(demo, "run_session", return_value=session):
            return demo.run_and_validate(
                mode=mode,
                paths=paths,
                direct_entry=direct,
                disable=disable,
                low_memory=low_memory,
                network_policy=self.network,
                package_info=self.package,
            )

    def test_successful_host_only_and_selector_reports(self):
        report, stdout, stderr = self.run_validation(self.fake_session())
        self.assertTrue(report["ok"])
        self.assertEqual(report["mode"], "host-only")
        self.assertEqual(report["entry"]["kind"], "loader")
        self.assertEqual(report["stats"]["native_calls"], 4)
        self.assertEqual(stdout, b"OK\n\n")
        self.assertIn(b"OZMA_JS_STATS", stderr)

        selector_session = self.fake_session(
            selection_line='OZMA_JS_SELECTION {"selected": true, "reason": "selected"}'
        )
        report, _, _ = self.run_validation(selector_session, mode="selector")
        self.assertEqual(
            report["selection"], {"selected": True, "reason": "selected"}
        )

        direct_session = self.fake_session()
        direct_session["proc_proof"]["entry_script_basenames"] = ["preload.cjs"]
        direct_session["entry_argument_proof"]["entries"] = [
            str(Path(self.paths["entry_direct"]).resolve())
        ]
        report, _, _ = self.run_validation(direct_session, direct=True)
        self.assertEqual(report["entry"]["kind"], "direct")

    def test_disabled_and_low_memory_validation(self):
        disabled = self.fake_session(
            disable=True,
            selection_line='OZMA_JS_SELECTION {"selected": false, "reason": "disabled"}',
        )
        report, _, _ = self.run_validation(
            disabled, mode="selector", disable=True
        )
        self.assertIsNone(report["stats"])
        self.assertEqual(report["selection"]["reason"], "disabled")

        low = self.fake_session(low_memory=True)
        report, _, _ = self.run_validation(low, low_memory=True)
        self.assertTrue(report["flags"]["low_memory"])

    def test_auth_header_or_extra_request_fails_validation(self):
        bad = self.fake_session(auth_headers=["authorization"])
        with redirect_stderr(io.StringIO()):
            with self.assertRaises(demo.DemoError) as caught:
                self.run_validation(bad)
        self.assertIn("provider auth headers present", str(caught.exception))

        extra = self.fake_session()
        extra["requests"].append(dict(extra["requests"][0]))
        with redirect_stderr(io.StringIO()):
            with self.assertRaises(demo.DemoError) as caught:
                self.run_validation(extra)
        self.assertIn("expected exactly 1 provider request", str(caught.exception))

    def test_wrong_reply_or_entry_argument_fails(self):
        wrong_reply = self.fake_session()
        wrong_reply["stdout"] = b"OK\n"
        with redirect_stderr(io.StringIO()):
            with self.assertRaises(demo.DemoError) as caught:
                self.run_validation(wrong_reply)
        self.assertIn("stdout was not exact visible reply", str(caught.exception))

        wrong_entry = self.fake_session()
        wrong_entry["entry_argument_proof"]["all_entries_match_expected"] = False
        with redirect_stderr(io.StringIO()):
            with self.assertRaises(demo.DemoError) as caught:
                self.run_validation(wrong_entry)
        self.assertIn("host entry argument mismatch", str(caught.exception))

    def test_selector_requires_selected_positive(self):
        fallback = self.fake_session(
            selection_line='OZMA_JS_SELECTION {"selected": false, "reason": "payload_sha256_mismatch"}',
            stats_line=None,
        )
        with redirect_stderr(io.StringIO()):
            with self.assertRaises(demo.DemoError) as caught:
                self.run_validation(fallback, mode="selector")
        text = str(caught.exception)
        self.assertIn("selector did not select pinned profile", text)
        self.assertIn("expected exactly one dispatch stats line", text)


class HelperTests(unittest.TestCase):
    def test_prefixed_json_lines(self):
        raw, parsed = demo._prefixed_json_lines(
            ["noise", 'OZMA_JS_STATS {"native_calls": 1}', "OZMA_JS_STATS {\"x\":2}"],
            "OZMA_JS_STATS ",
        )
        self.assertEqual(len(raw), 2)
        self.assertEqual(parsed, [{"native_calls": 1}, {"x": 2}])
        with self.assertRaises(demo.DemoError):
            demo._prefixed_json_lines(["OZMA_JS_STATS not-json"], "OZMA_JS_STATS ")
        with self.assertRaises(demo.DemoError):
            demo._prefixed_json_lines(["OZMA_JS_STATS [1,2]"], "OZMA_JS_STATS ")

    def test_sensitive_header_names(self):
        for name in (
            "authorization",
            "x-api-key",
            "X-Auth-Token",
            "cookie",
            "proxy-authorization",
        ):
            self.assertTrue(demo._sensitive_header(name), name)
        for name in ("content-type", "host", "x-request-id"):
            self.assertFalse(demo._sensitive_header(name), name)


if __name__ == "__main__":
    unittest.main(verbosity=2)
