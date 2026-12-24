#!/usr/bin/env python3
"""Differential, control and pinned-Copilot tests for ozma_dispatch.

Stdlib only. Build first with:
  cargo build --release --offline
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
DISPATCH = HERE.parent
FIXTURES = HERE / "fixtures"
HOST = (DISPATCH.parent / "host/target/release/ozma-js").resolve(strict=True)
PRELOAD = DISPATCH / "preload.cjs"
ADDON = DISPATCH / "target/release/libozma_dispatch.so"
SELECTOR = DISPATCH / "target/release/ozma-selector"
TEMP_BASE = Path("/tmp/opencode") if Path("/tmp/opencode").is_dir() else None
REFERENCE_NODE = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node"
)
COPILOT_ENTRY = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/@github/copilot/index.js"
).resolve()
COPILOT_SHA256 = "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf"
STATS_PREFIX = b"OZMA_JS_STATS "


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def base_env(home: Path, extra=None, copilot=False):
    env = {
        "HOME": str(home),
        "TMPDIR": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_STATE_HOME": str(home / ".local/state"),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
    }
    if copilot:
        env.update(
            {
                "COPILOT_AUTO_UPDATE": "false",
                "COPILOT_OFFLINE": "true",
                "HTTP_PROXY": "http://127.0.0.1:1",
                "HTTPS_PROXY": "http://127.0.0.1:1",
                "ALL_PROXY": "http://127.0.0.1:1",
                "NO_PROXY": "",
            }
        )
    if extra:
        for key, value in extra.items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = str(value)
    return env


def run_process(cmd, env, cwd, timeout=90):
    return subprocess.run(
        [str(part) for part in cmd],
        cwd=str(cwd),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )


def parse_stats(stderr: bytes):
    lines = stderr.splitlines()
    stat_lines = [line for line in lines if line.startswith(STATS_PREFIX)]
    if len(stat_lines) != 1:
        raise AssertionError(
            f"expected exactly one stats line, saw {len(stat_lines)}: {stderr!r}"
        )
    payload = json.loads(stat_lines[0][len(STATS_PREFIX) :].decode("utf-8"))
    remaining_lines = [line for line in lines if not line.startswith(STATS_PREFIX)]
    remaining = b"\n".join(remaining_lines)
    if remaining_lines and stderr.endswith(b"\n"):
        remaining += b"\n"
    return payload, remaining


class DispatchTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not ADDON.is_file():
            raise RuntimeError(f"missing {ADDON}; run cargo build --release --offline")
        if not SELECTOR.is_file():
            raise RuntimeError(f"missing {SELECTOR}; run cargo build --release --offline")
        if not PRELOAD.is_file():
            raise RuntimeError(f"missing {PRELOAD}")
        cls._tmp = tempfile.TemporaryDirectory(
            prefix="ozma-dispatch-tests-", dir=str(TEMP_BASE) if TEMP_BASE else None
        )
        cls.root = Path(cls._tmp.name)
        cls.home = cls.root / "home"
        cls.work = cls.root / "work"
        cls.home.mkdir()
        cls.work.mkdir()
        for sub in (".config", ".cache", ".local/share", ".local/state"):
            (cls.home / sub).mkdir(parents=True, exist_ok=True)
        cls.env = base_env(cls.home)

    @classmethod
    def tearDownClass(cls):
        cls._tmp.cleanup()

    def run_fixture(self, fixture, policy=None, extra=None, args=(), env_overrides=None):
        entry = (FIXTURES / fixture).resolve()
        cmd = [HOST, "--require", PRELOAD, entry, *args]
        env = dict(self.env)
        if policy is not None:
            env.update(
                {
                    "OZMA_JS_ENTRY": str(entry),
                    "OZMA_JS_DISPATCH": policy,
                    "OZMA_JS_ADDON": str(ADDON),
                }
            )
        if extra:
            for key, value in extra.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = str(value)
        if env_overrides:
            for key, value in env_overrides.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = str(value)
        return run_process(cmd, env, self.work)

    def test_direct_addon_safety_and_errors(self):
        result = run_process(
            [HOST, FIXTURES / "direct_addon.cjs", ADDON], self.env, self.work
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, b"")
        data = json.loads(result.stdout)
        self.assertEqual(data["exports"], ["basename", "dirname", "getStats"])
        self.assertEqual(data["initial"], {"native_calls": 0, "peak_scratch_bytes": 0})
        self.assertEqual(data["first"]["ok"], "b")
        self.assertEqual(data["second"]["ok"], "//a")
        self.assertEqual(data["third"]["ok"], "")
        self.assertEqual(data["third"]["units"], [])
        self.assertEqual(data["invalid"]["noArgsBasename"]["error"]["name"], "TypeError")
        self.assertEqual(data["invalid"]["numberBasename"]["error"]["name"], "TypeError")
        self.assertEqual(data["invalid"]["suffixBasename"]["error"]["name"], "TypeError")
        self.assertEqual(
            data["invalid"]["tooLongBasename"]["error"]["name"], "RangeError"
        )
        self.assertEqual(data["invalid"]["noArgsDirname"]["error"]["name"], "TypeError")
        self.assertEqual(data["invalid"]["objectDirname"]["error"]["name"], "TypeError")
        self.assertEqual(data["invalid"]["extraDirname"]["error"]["name"], "TypeError")
        self.assertEqual(
            data["invalid"]["tooLongDirname"]["error"]["name"], "RangeError"
        )
        self.assertEqual(data["final"], {"native_calls": 3, "peak_scratch_bytes": 12})
        self.assertEqual(data["final"]["native_calls"], 3)

    def test_differential_posix_path_v1(self):
        entry = (FIXTURES / "differential.mjs").resolve()
        baseline = run_process([HOST, entry], self.env, self.work)
        self.assertEqual(baseline.returncode, 0, baseline.stderr)
        self.assertEqual(baseline.stderr, b"")

        dispatch = self.run_fixture("differential.mjs", policy="posix-path-v1")
        self.assertEqual(dispatch.returncode, 0, dispatch.stderr)
        self.assertEqual(dispatch.stdout, baseline.stdout)
        self.assertEqual(dispatch.stderr, baseline.stderr)

        stats_run = self.run_fixture(
            "differential.mjs",
            policy="posix-path-v1",
            extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
        )
        self.assertEqual(stats_run.returncode, 0, stats_run.stderr)
        self.assertEqual(stats_run.stdout, baseline.stdout)
        stats, rest = parse_stats(stats_run.stderr)
        self.assertEqual(rest, b"")
        self.assertGreater(stats["native_calls"], 0)
        self.assertGreater(stats["fallback_calls"], 0)
        self.assertGreater(stats["peak_scratch_bytes"], 0)
        self.assertLessEqual(stats["peak_scratch_bytes"], 8194)
        self.assertEqual(
            stats["direct_entry_calls"],
            stats["direct_basename_calls"] + stats["direct_dirname_calls"],
        )
        self.assertGreaterEqual(stats["native_calls"], stats["direct_entry_calls"])
        self.assertGreater(stats["direct_basename_calls"], 0)
        self.assertGreater(stats["direct_dirname_calls"], 0)

        basename_only = self.run_fixture(
            "differential.mjs",
            policy="basename-v1",
            extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
        )
        self.assertEqual(basename_only.returncode, 0, basename_only.stderr)
        self.assertEqual(basename_only.stdout, baseline.stdout)
        bstats, brest = parse_stats(basename_only.stderr)
        self.assertEqual(brest, b"")
        self.assertEqual(bstats["direct_dirname_calls"], 0)
        self.assertEqual(bstats["direct_entry_calls"], bstats["direct_basename_calls"])
        # basename-only policy must not wrap dirname, so aggregate native calls
        # are fewer than the joint policy on this fixture.
        self.assertLess(bstats["native_calls"], stats["native_calls"])

        if REFERENCE_NODE.is_file():
            reference = run_process([REFERENCE_NODE, entry], self.env, self.work)
            self.assertEqual(reference.returncode, 0, reference.stderr)
            self.assertEqual(reference.stdout, baseline.stdout)

    def test_probe_esm_cjs_and_policies(self):
        baseline = run_process(
            [HOST, (FIXTURES / "probe.mjs").resolve()], self.env, self.work
        )
        self.assertEqual(baseline.returncode, 0, baseline.stderr)
        baseline_data = json.loads(baseline.stdout)

        for policy in ("basename-v1", "posix-path-v1"):
            plain = self.run_fixture("probe.mjs", policy=policy)
            self.assertEqual(plain.returncode, 0, plain.stderr)
            self.assertEqual(plain.stdout, baseline.stdout)
            self.assertEqual(plain.stderr, b"")

            with_stats = self.run_fixture(
                "probe.mjs",
                policy=policy,
                extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
            )
            self.assertEqual(with_stats.returncode, 0, with_stats.stderr)
            self.assertEqual(with_stats.stdout, baseline.stdout)
            stats, rest = parse_stats(with_stats.stderr)
            self.assertEqual(rest, b"")
            self.assertEqual(
                stats["direct_entry_calls"],
                stats["direct_basename_calls"] + stats["direct_dirname_calls"],
            )
            if policy == "basename-v1":
                self.assertEqual(stats["direct_dirname_calls"], 0)
                self.assertEqual(stats["native_calls"], 3)
                self.assertEqual(stats["fallback_calls"], 2)
                self.assertEqual(stats["direct_basename_calls"], 3)
                self.assertEqual(stats["direct_entry_calls"], 3)
            else:
                self.assertGreater(stats["native_calls"], 3)
                self.assertGreater(stats["direct_dirname_calls"], 0)
                self.assertGreater(stats["direct_basename_calls"], 0)
                self.assertEqual(stats["fallback_calls"], 4)

        # Default/no-env run has no stats and leaves the original behavior.
        default = run_process(
            [HOST, "--require", PRELOAD, (FIXTURES / "probe.mjs").resolve()],
            self.env,
            self.work,
        )
        self.assertEqual(default.returncode, 0, default.stderr)
        self.assertEqual(default.stdout, baseline.stdout)
        self.assertEqual(default.stderr, b"")
        self.assertNotIn(b"OZMA_JS_STATS", default.stdout + default.stderr)

        # Attribution without stats mode stays off and emits no stats line.
        attribution_only = self.run_fixture(
            "probe.mjs",
            policy="posix-path-v1",
            extra={"OZMA_JS_ATTRIBUTION": "1", "OZMA_JS_STATS": None},
        )
        self.assertEqual(attribution_only.returncode, 0, attribution_only.stderr)
        self.assertEqual(attribution_only.stdout, baseline.stdout)
        self.assertEqual(attribution_only.stderr, b"")

        # Stats mode without attribution omits attribution fields.
        stats_only = self.run_fixture(
            "probe.mjs",
            policy="posix-path-v1",
            extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": None},
        )
        self.assertEqual(stats_only.returncode, 0, stats_only.stderr)
        self.assertEqual(stats_only.stdout, baseline.stdout)
        stats, rest = parse_stats(stats_only.stderr)
        self.assertEqual(rest, b"")
        self.assertEqual(
            set(stats), {"native_calls", "fallback_calls", "peak_scratch_bytes"}
        )
        self.assertEqual(baseline_data["lengths"], [2, 1])
        self.assertEqual(
            sorted(baseline_data.keys()),
            sorted(json.loads(with_stats.stdout).keys()),
        )

    def test_attribution_immediate_vs_transitive(self):
        baseline = run_process(
            [HOST, (FIXTURES / "attribution.mjs").resolve()], self.env, self.work
        )
        self.assertEqual(baseline.returncode, 0, baseline.stderr)
        run = self.run_fixture(
            "attribution.mjs",
            policy="posix-path-v1",
            extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(run.stdout, baseline.stdout)
        stats, rest = parse_stats(run.stderr)
        self.assertEqual(rest, b"")
        # 2 direct calls from the entry, 2 transitive calls from helper.mjs.
        self.assertEqual(stats["direct_basename_calls"], 1)
        self.assertEqual(stats["direct_dirname_calls"], 1)
        self.assertEqual(stats["direct_entry_calls"], 2)
        self.assertGreaterEqual(stats["native_calls"], 4)
        self.assertEqual(stats["fallback_calls"], 0)

        # basename-v1 only attributes basename and does not intercept dirname.
        basename_only = self.run_fixture(
            "attribution.mjs",
            policy="basename-v1",
            extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
        )
        self.assertEqual(basename_only.returncode, 0, basename_only.stderr)
        self.assertEqual(basename_only.stdout, baseline.stdout)
        bstats, brest = parse_stats(basename_only.stderr)
        self.assertEqual(brest, b"")
        self.assertEqual(bstats["direct_basename_calls"], 1)
        self.assertEqual(bstats["direct_dirname_calls"], 0)
        self.assertEqual(bstats["direct_entry_calls"], 1)
        self.assertEqual(bstats["fallback_calls"], 0)

    def test_gating_controls(self):
        entry = (FIXTURES / "probe.mjs").resolve()
        baseline = run_process([HOST, entry], self.env, self.work)
        self.assertEqual(baseline.returncode, 0)
        stats_on = {"OZMA_JS_STATS": "1"}

        controls = [
            ("wrong_dispatch", {"OZMA_JS_DISPATCH": "posix-path-v2"}),
            ("missing_dispatch", {"OZMA_JS_DISPATCH": None}),
            ("relative_entry_env", {"OZMA_JS_ENTRY": "fixtures/probe.mjs"}),
            ("relative_addon", {"OZMA_JS_ADDON": "target/release/libozma_dispatch.so"}),
            ("non_so_addon", {"OZMA_JS_ADDON": str(PRELOAD)}),
            ("missing_addon", {"OZMA_JS_ADDON": str(self.root / "missing.so")}),
        ]
        for name, overrides in controls:
            with self.subTest(control=name):
                env = dict(self.env)
                env.update(
                    {
                        "OZMA_JS_ENTRY": str(entry),
                        "OZMA_JS_DISPATCH": "posix-path-v1",
                        "OZMA_JS_ADDON": str(ADDON),
                    }
                )
                env.update(stats_on)
                for key, value in overrides.items():
                    if value is None:
                        env.pop(key, None)
                    else:
                        env[key] = value
                result = run_process(
                    [HOST, "--require", PRELOAD, entry], env, self.work
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, baseline.stdout)
                self.assertNotIn(b"OZMA_JS_STATS", result.stdout + result.stderr)

        # argv[1] differs from canonical OZMA_JS_ENTRY.
        other_entry = self.work / "different-entry.mjs"
        other_entry.write_bytes(entry.read_bytes())
        env = dict(self.env)
        env.update(
            {
                "OZMA_JS_ENTRY": str(entry),
                "OZMA_JS_DISPATCH": "posix-path-v1",
                "OZMA_JS_ADDON": str(ADDON),
                "OZMA_JS_STATS": "1",
            }
        )
        result = run_process(
            [HOST, "--require", PRELOAD, other_entry.resolve()], env, self.work
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, baseline.stdout)
        self.assertNotIn(b"OZMA_JS_STATS", result.stdout + result.stderr)

        # Non-canonical symlink entry path is rejected.
        symlink = self.work / "probe-link.mjs"
        if symlink.exists() or symlink.is_symlink():
            symlink.unlink()
        symlink.symlink_to(entry)
        env = dict(self.env)
        env.update(
            {
                "OZMA_JS_ENTRY": str(symlink),
                "OZMA_JS_DISPATCH": "posix-path-v1",
                "OZMA_JS_ADDON": str(ADDON),
                "OZMA_JS_STATS": "1",
            }
        )
        result = run_process([HOST, "--require", PRELOAD, symlink], env, self.work)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, baseline.stdout)
        self.assertNotIn(b"OZMA_JS_STATS", result.stdout + result.stderr)

    def test_worker_and_fork_gating(self):
        for fixture in ("worker_entry.mjs", "fork_parent.cjs"):
            with self.subTest(fixture=fixture):
                entry = (FIXTURES / fixture).resolve()
                baseline = run_process([HOST, entry], self.env, self.work)
                self.assertEqual(baseline.returncode, 0, baseline.stderr)
                run = self.run_fixture(
                    fixture,
                    policy="posix-path-v1",
                    extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
                )
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertEqual(run.stdout, baseline.stdout)
                stats, rest = parse_stats(run.stderr)
                self.assertEqual(rest, b"")
                self.assertGreaterEqual(stats["native_calls"], 2)
                if fixture == "worker_entry.mjs":
                    self.assertEqual(stats["native_calls"], 2)
                self.assertEqual(stats["direct_entry_calls"], 2)
                self.assertEqual(stats["direct_basename_calls"], 1)
                self.assertEqual(stats["direct_dirname_calls"], 1)
                self.assertEqual(stats["fallback_calls"], 0)

    def test_selector_selection_and_controls(self):
        entry = (FIXTURES / "probe.mjs").resolve()
        baseline = run_process([HOST, entry], self.env, self.work)
        self.assertEqual(baseline.returncode, 0)

        def selector(policy, extra=None, sha=COPILOT_SHA256, addon=ADDON):
            cmd = [
                SELECTOR,
                "--host",
                HOST,
                "--preload",
                PRELOAD,
                "--addon",
                addon,
                "--entry",
                entry,
            ]
            if policy is not None:
                cmd += ["--policy", policy]
            if sha is not None:
                cmd += ["--entry-sha256", sha]
            cmd += ["--", "--ignored-app-arg"]
            # probe.mjs ignores extra argv.
            env = dict(self.env)
            if extra:
                env.update(extra)
            return run_process(cmd, env, self.work)

        probe_sha = sha256_file(entry)
        selected = selector(
            "posix-path-v1",
            extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
            sha=probe_sha,
        )
        self.assertEqual(selected.returncode, 0, selected.stderr)
        self.assertEqual(selected.stdout, baseline.stdout)
        stats, rest = parse_stats(selected.stderr)
        self.assertEqual(rest, b"")
        self.assertGreater(stats["native_calls"], 0)
        self.assertGreater(stats["direct_basename_calls"], 0)
        self.assertGreater(stats["direct_dirname_calls"], 0)

        basename_only = selector(
            "basename-v1",
            extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
            sha=probe_sha,
        )
        self.assertEqual(basename_only.returncode, 0, basename_only.stderr)
        self.assertEqual(basename_only.stdout, baseline.stdout)
        bstats, brest = parse_stats(basename_only.stderr)
        self.assertEqual(brest, b"")
        self.assertEqual(bstats["direct_dirname_calls"], 0)
        self.assertGreater(bstats["direct_basename_calls"], 0)

        disabled_cases = [
            ("no_policy", None, probe_sha, ADDON),
            ("unknown_policy", "other-v1", probe_sha, ADDON),
            ("hash_mismatch", "posix-path-v1", "0" * 64, ADDON),
            ("missing_addon", "posix-path-v1", probe_sha, self.root / "missing.so"),
            ("non_so_addon", "posix-path-v1", probe_sha, PRELOAD),
        ]
        for name, policy, sha, addon in disabled_cases:
            with self.subTest(control=name):
                result = selector(
                    policy,
                    extra={"OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
                    sha=sha,
                    addon=addon,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, baseline.stdout)
                self.assertNotIn(b"OZMA_JS_STATS", result.stdout + result.stderr)

        # No hash option still allows explicit policy selection.
        no_hash = selector(
            "posix-path-v1",
            extra={"OZMA_JS_STATS": "1"},
            sha=None,
        )
        self.assertEqual(no_hash.returncode, 0, no_hash.stderr)
        nstats, nrest = parse_stats(no_hash.stderr)
        self.assertEqual(nrest, b"")
        self.assertNotIn("direct_entry_calls", nstats)

    def _private_copilot_env(self, root: Path):
        home = root / "home"
        work = root / "work"
        home.mkdir()
        work.mkdir()
        for sub in (".config", ".cache", ".local/share", ".local/state"):
            (home / sub).mkdir(parents=True, exist_ok=True)
        env = base_env(home, copilot=True)
        if not str(home.resolve()).startswith(str(root.resolve())):
            raise AssertionError("private home escaped temp root")
        return home, work, env

    def test_real_copilot_version_help_byte_exact_and_stats(self):
        self.assertTrue(COPILOT_ENTRY.is_file(), f"missing {COPILOT_ENTRY}")
        self.assertEqual(sha256_file(COPILOT_ENTRY), COPILOT_SHA256)
        expected_stats = {
            "native_calls": 28,
            "fallback_calls": 0,
            "peak_scratch_bytes": 184,
            "direct_entry_calls": 9,
            "direct_dirname_calls": 9,
            "direct_basename_calls": 0,
        }
        for flag in ("--version", "--help"):
            with self.subTest(flag=flag):
                roots = []
                try:
                    base_root = Path(
                        tempfile.mkdtemp(
                            prefix="ozma-dispatch-copilot-base-",
                            dir=str(TEMP_BASE) if TEMP_BASE else None,
                        )
                    )
                    roots.append(base_root)
                    _, base_work, base_env = self._private_copilot_env(base_root)
                    baseline = run_process(
                        [HOST, COPILOT_ENTRY, flag], base_env, base_work
                    )
                    self.assertEqual(baseline.returncode, 0, baseline.stderr)

                    dispatch_root = Path(
                        tempfile.mkdtemp(
                            prefix="ozma-dispatch-copilot-dispatch-",
                            dir=str(TEMP_BASE) if TEMP_BASE else None,
                        )
                    )
                    roots.append(dispatch_root)
                    _, dispatch_work, dispatch_private_env = self._private_copilot_env(
                        dispatch_root
                    )
                    # No stats: byte-for-byte stdout, stderr and exit status.
                    plain = run_process(
                        [
                            SELECTOR,
                            "--host",
                            HOST,
                            "--preload",
                            PRELOAD,
                            "--addon",
                            ADDON,
                            "--entry",
                            COPILOT_ENTRY,
                            "--policy",
                            "posix-path-v1",
                            "--entry-sha256",
                            COPILOT_SHA256,
                            "--",
                            flag,
                        ],
                        dispatch_private_env,
                        dispatch_work,
                        timeout=120,
                    )
                    self.assertEqual(plain.returncode, baseline.returncode)
                    self.assertEqual(plain.stdout, baseline.stdout)
                    self.assertEqual(plain.stderr, baseline.stderr)
                    self.assertNotIn(b"OZMA_JS_STATS", plain.stdout + plain.stderr)

                    att_root = Path(
                        tempfile.mkdtemp(
                            prefix="ozma-dispatch-copilot-attr-",
                            dir=str(TEMP_BASE) if TEMP_BASE else None,
                        )
                    )
                    roots.append(att_root)
                    _, att_work, att_env = self._private_copilot_env(att_root)
                    attributed = run_process(
                        [
                            SELECTOR,
                            "--host",
                            HOST,
                            "--preload",
                            PRELOAD,
                            "--addon",
                            ADDON,
                            "--entry",
                            COPILOT_ENTRY,
                            "--policy",
                            "posix-path-v1",
                            "--entry-sha256",
                            COPILOT_SHA256,
                            "--",
                            flag,
                        ],
                        {**att_env, "OZMA_JS_STATS": "1", "OZMA_JS_ATTRIBUTION": "1"},
                        att_work,
                        timeout=120,
                    )
                    self.assertEqual(attributed.returncode, 0, attributed.stderr)
                    self.assertEqual(attributed.stdout, baseline.stdout)
                    stats, rest = parse_stats(attributed.stderr)
                    self.assertEqual(rest, baseline.stderr)
                    self.assertEqual(stats, expected_stats)

                    # basename-v1 stays basename-only on the real app.
                    basename_root = Path(
                        tempfile.mkdtemp(
                            prefix="ozma-dispatch-copilot-basename-",
                            dir=str(TEMP_BASE) if TEMP_BASE else None,
                        )
                    )
                    roots.append(basename_root)
                    _, basename_work, basename_env = self._private_copilot_env(
                        basename_root
                    )
                    basename_run = run_process(
                        [
                            SELECTOR,
                            "--host",
                            HOST,
                            "--preload",
                            PRELOAD,
                            "--addon",
                            ADDON,
                            "--entry",
                            COPILOT_ENTRY,
                            "--policy",
                            "basename-v1",
                            "--entry-sha256",
                            COPILOT_SHA256,
                            "--",
                            flag,
                        ],
                        {
                            **basename_env,
                            "OZMA_JS_STATS": "1",
                            "OZMA_JS_ATTRIBUTION": "1",
                        },
                        basename_work,
                        timeout=120,
                    )
                    self.assertEqual(basename_run.returncode, 0, basename_run.stderr)
                    self.assertEqual(basename_run.stdout, baseline.stdout)
                    bstats, brest = parse_stats(basename_run.stderr)
                    self.assertEqual(brest, baseline.stderr)
                    self.assertEqual(bstats["direct_dirname_calls"], 0)
                    self.assertEqual(bstats["direct_basename_calls"], 0)
                    self.assertEqual(bstats["direct_entry_calls"], 0)
                    self.assertEqual(bstats["native_calls"], 1)
                finally:
                    for root in roots:
                        shutil.rmtree(root, ignore_errors=True)
        self.assertEqual(sha256_file(COPILOT_ENTRY), COPILOT_SHA256)

    def _run_copilot_pty(self, cmd, env, cwd, timeout=25):
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))

        def child_setup():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        proc = subprocess.Popen(
            [str(part) for part in cmd],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            cwd=str(cwd),
            env=env,
            close_fds=True,
            preexec_fn=child_setup,
        )
        os.close(slave)
        buffer = bytearray()

        def pump():
            ready, _, _ = select.select([master], [], [], 0.1)
            if not ready:
                return
            try:
                chunk = os.read(master, 65536)
            except OSError:
                chunk = b""
            if chunk:
                buffer.extend(chunk)

        def wait_for(needle, start, seconds):
            deadline = time.monotonic() + seconds
            while bytes(needle) not in bytes(buffer[start:]):
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"timed out waiting for {needle!r}")
                pump()
                if proc.poll() is not None:
                    # Drain any final pty bytes before deciding.
                    for _ in range(5):
                        pump()
                    if bytes(needle) in bytes(buffer[start:]):
                        return
                    raise RuntimeError(
                        f"process exited before {needle!r}; tail={bytes(buffer[-400:])!r}"
                    )

        def drain_quiet(quiet=0.4, maximum=2.0):
            deadline = time.monotonic() + maximum
            last_data = time.monotonic()
            while time.monotonic() < deadline:
                ready, _, _ = select.select([master], [], [], 0.05)
                if ready:
                    try:
                        chunk = os.read(master, 65536)
                    except OSError:
                        chunk = b""
                    if chunk:
                        buffer.extend(chunk)
                        last_data = time.monotonic()
                    elif proc.poll() is not None:
                        break
                elif time.monotonic() - last_data >= quiet:
                    break

        try:
            wait_for(b"Confirm with number keys", 0, timeout)
            drain_quiet()
            prompt_bytes = bytes(buffer)
            resize_mark = len(buffer)
            fcntl.ioctl(
                master, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0)
            )
            try:
                os.kill(proc.pid, signal.SIGWINCH)
            except ProcessLookupError:
                pass
            wait_for(b"Confirm with number keys", resize_mark, 5)
            drain_quiet(quiet=0.7, maximum=3.0)
            time.sleep(0.5)
            resized_redraw = True

            interrupts = None
            for count in (1, 2):
                os.write(master, b"\x03")
                deadline = time.monotonic() + 0.5
                while proc.poll() is None and time.monotonic() < deadline:
                    pump()
                if proc.poll() is not None:
                    interrupts = count
                    break
                time.sleep(0.25)
            if proc.poll() is None:
                # Give the second interrupt a little extra time to unwind.
                deadline = time.monotonic() + 2.0
                while proc.poll() is None and time.monotonic() < deadline:
                    pump()
            exited_cleanly = proc.poll() is not None
            if proc.poll() is None:
                proc.kill()
            exit_code = proc.wait(timeout=5)
            for _ in range(20):
                pump()
                if proc.poll() is not None:
                    try:
                        ready, _, _ = select.select([master], [], [], 0.02)
                        if not ready:
                            break
                        os.read(master, 65536)
                    except OSError:
                        break
            # Ensure all remaining bytes are collected into buffer.
            while True:
                ready, _, _ = select.select([master], [], [], 0.02)
                if not ready:
                    break
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    break
                if not chunk:
                    break
                buffer.extend(chunk)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            os.close(master)
        return {
            "exit_code": exit_code,
            "interrupts": interrupts,
            "resized_redraw": resized_redraw,
            "exited_cleanly": exited_cleanly,
            "prompt_bytes": prompt_bytes,
            "output": bytes(buffer),
        }

    def test_real_copilot_pty_with_attribution(self):
        if not COPILOT_ENTRY.is_file():
            self.skipTest("pinned Copilot entry unavailable")
        roots = []
        try:
            base_root = Path(
                tempfile.mkdtemp(
                    prefix="ozma-dispatch-pty-base-",
                    dir=str(TEMP_BASE) if TEMP_BASE else None,
                )
            )
            roots.append(base_root)
            _, base_work, base_private_env = self._private_copilot_env(base_root)
            baseline = self._run_copilot_pty(
                [HOST, COPILOT_ENTRY], base_private_env, base_work, timeout=30
            )
            self.assertEqual(baseline["exit_code"], 0)
            self.assertEqual(baseline["interrupts"], 2)
            self.assertTrue(baseline["exited_cleanly"])
            self.assertTrue(baseline["resized_redraw"])
            self.assertIn(b"Confirm with number keys", baseline["output"])

            dispatch_root = Path(
                tempfile.mkdtemp(
                    prefix="ozma-dispatch-pty-dispatch-",
                    dir=str(TEMP_BASE) if TEMP_BASE else None,
                )
            )
            roots.append(dispatch_root)
            _, dispatch_work, dispatch_private_env = self._private_copilot_env(
                dispatch_root
            )
            attributed = self._run_copilot_pty(
                [
                    SELECTOR,
                    "--host",
                    HOST,
                    "--preload",
                    PRELOAD,
                    "--addon",
                    ADDON,
                    "--entry",
                    COPILOT_ENTRY,
                    "--policy",
                    "posix-path-v1",
                    "--entry-sha256",
                    COPILOT_SHA256,
                    "--",
                ],
                {
                    **dispatch_private_env,
                    "OZMA_JS_STATS": "1",
                    "OZMA_JS_ATTRIBUTION": "1",
                },
                dispatch_work,
                timeout=30,
            )
            self.assertEqual(attributed["exit_code"], 0, attributed["output"][-1000:])
            self.assertEqual(attributed["interrupts"], 2)
            self.assertTrue(attributed["exited_cleanly"])
            self.assertTrue(attributed["resized_redraw"])
            self.assertIn(b"Confirm with number keys", attributed["output"])
            matches = re.findall(rb"OZMA_JS_STATS (\{[^\r\n]*\})", attributed["output"])
            self.assertEqual(len(matches), 1, attributed["output"][-1000:])
            stats = json.loads(matches[0].decode("utf-8"))
            self.assertGreater(stats["native_calls"], 0)
            self.assertEqual(
                stats["direct_entry_calls"],
                stats["direct_basename_calls"] + stats["direct_dirname_calls"],
            )
            self.assertGreater(stats["direct_dirname_calls"], 0)
            self.assertLessEqual(stats["peak_scratch_bytes"], 8194)
            print(f"\nPTY attribution stats: {json.dumps(stats, sort_keys=True)}")
            cleaned = re.sub(
                rb"OZMA_JS_STATS \{[^\r\n]*\}\r?\n?", b"", attributed["output"]
            )
            if cleaned != baseline["output"]:
                print("PTY note: raw output differed after removing stats line")
        finally:
            for root in roots:
                shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
