#!/usr/bin/env python3
"""Tests for the J12 placement preload and harness (placement/ only).

Runs inside a disposable private user/network namespace (`unshare -Urn`) with
no ambient environment, no credentials and no tool grants. Fixture tests use
disposable directories and a mock addon; live pair tests use a mock addon with
the real pinned app on synthetic loopback.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

TESTS = Path(__file__).resolve().parent
ROOT = TESTS.parent
sys.path.insert(0, str(ROOT))
import run_placement as rp  # noqa: E402
import pty_engine24 as base  # noqa: E402

PRELOAD = ROOT / "placement_preload.cjs"
RESULTS = ROOT / "results"
ENGINE = rp.DEFAULT_ENGINE
PACKAGE = rp.DEFAULT_PACKAGE
REUSED_PTY_ENGINE24_SHA256 = (
    "c9b70483504628ee3d18fd9e0c583ed8f54f6376962e14957756920c70d2f7d8"
)
EXPECTED_HASHES = {
    "npm-loader.js": "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b",
    "index.js": "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d",
    "app.js": "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03",
}
FORBIDDEN_PATTERNS = [
    r"/[A-Za-z0-9_.-]+/",
    r"Bearer\s",
    r"HOME=",
    r"const record_",
    r"```ts",
    r"ENDREPLY",
    r"CTXMARK_",
    r"generate a sample",
    r"J12_PLACEMENT_SECRET",
    r"strings\.node",
]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def ensure_netns() -> None:
    if "--in-netns" in sys.argv:
        return
    unshare = shutil.which("unshare")
    if not unshare:
        raise SystemExit("unshare is required to enforce network denial")
    os.execv(
        unshare,
        [
            unshare,
            "-Urn",
            sys.executable,
            str(Path(__file__).resolve()),
            *sys.argv[1:],
            "--in-netns",
        ],
    )


def assert_sanitized(test: unittest.TestCase, value: object) -> None:
    text = value if isinstance(value, str) else json.dumps(value, sort_keys=True)
    for pattern in FORBIDDEN_PATTERNS:
        test.assertIsNone(re.search(pattern, text), f"forbidden: {pattern}")


MOCK_ADDON = r"""
'use strict';
if (process.env.MOCK_ADDON_MARKER_FILE) {
  require('node:fs').writeFileSync(process.env.MOCK_ADDON_MARKER_FILE, 'loaded');
}
const state = { calls: 0, reentrant: false, nestedLength: 0 };
const globalCounters = {
  open_handles: 0,
  live_backings: 0,
  mapped_bytes: 0,
  total_backings: 0,
  unmapped_backings: 0,
  sealed_copy_bytes: 0,
  strings: 0,
  external: 0,
  finalized: 0,
  live_external: 0,
  from_string_calls: 0,
  from_string_external: 0,
  from_string_fallbacks_capacity: 0,
  from_string_fallbacks_error: 0,
  from_string_empty: 0,
  from_string_copied_bytes: 0,
};
let depth = 0;
function global_stats() {
  return JSON.stringify(globalCounters);
}
function fromString(s) {
  state.calls += 1;
  globalCounters.from_string_calls += 1;
  if (typeof s !== 'string') throw new Error('non-primitive input');
  if (depth > 0) {
    state.reentrant = true;
    return s;
  }
  depth = 1;
  try {
    if (s.indexOf('MOCK_THROW') !== -1) {
      const error = new Error('mock addon failure');
      error.mock = true;
      throw error;
    }
    if (s.indexOf('MOCK_MISMATCH') !== -1) {
      return 'MISMATCH_' + s.length;
    }
    if (s.indexOf('MOCK_CAP_FALLBACK') !== -1) {
      globalCounters.from_string_fallbacks_capacity += 1;
      return s;
    }
    if (s.indexOf('MOCK_REENTER') !== -1) {
      const nested = [
        'const record_0_0 = {name:"sample"};',
        '\x1b[32m',
        'x'.repeat(17000),
      ].join('');
      state.nestedLength = nested.length;
    }
    globalCounters.from_string_external += 1;
    globalCounters.total_backings += 1;
    globalCounters.unmapped_backings += 1;
    globalCounters.sealed_copy_bytes += s.length * 2;
    globalCounters.from_string_copied_bytes += s.length * 2;
    return s;
  } finally {
    depth = 0;
  }
}
module.exports = { fromString, global_stats, state, globalCounters };
"""

FIXTURE_APP = r"""
'use strict';
const CODE = 'const record_0_0 = {name:"sample", count:0};' + 'J12_PLACEMENT_SECRET_CONTENT';
const ANSI = '\x1b[32m';
const desc = Object.getOwnPropertyDescriptor(Array.prototype, 'join');
const checks = {};
checks.arity = Array.prototype.join.length === 1 && Array.prototype.join.name === 'join';
checks.desc =
  desc.writable === true &&
  desc.enumerable === false &&
  desc.configurable === true &&
  typeof desc.value === 'function';
function makeLen(n, withCode, withAnsi, extra) {
  const lead =
    (withCode ? CODE : 'zzzz') +
    (withAnsi ? ANSI : 'yyyy') +
    (extra || '');
  return [lead, 'p'.repeat(n - lead.length)].join('');
}
const a = makeLen(16384, true, true, '');
checks.case16384 = a.length === 16384 && a.indexOf(CODE) !== -1;
const b = makeLen(16383, true, true, '');
checks.case16383 = b.length === 16383;
const c = makeLen(1000001, true, true, '');
checks.case1000001 = c.length === 1000001;
const d = makeLen(1000000, true, true, '');
checks.case1000000 = d.length === 1000000;
const e = makeLen(20000, false, true, '');
checks.noCode = e.length === 20000 && e.indexOf(CODE) === -1;
const f = makeLen(20000, true, false, '');
checks.noAnsi = f.length === 20000 && f.indexOf('\x1b[') === -1;
const g = makeLen(20000, true, true, 'MOCK_MISMATCH');
checks.mismatch = g.length === 20000 && g.startsWith(CODE) && g.indexOf('MOCK_MISMATCH') !== -1;
const h = makeLen(20001, true, true, 'MOCK_THROW');
checks.thrownAddon = h.length === 20001 && h.startsWith(CODE);
const r = makeLen(20002, true, true, 'MOCK_REENTER');
checks.reenter = r.length === 20002 && r.startsWith(CODE);
const cb = makeLen(20003, true, true, 'MOCK_CAP_FALLBACK');
checks.capacityFallback = cb.length === 20003 && cb.startsWith(CODE);

let getterCalls = 0;
const getterStr = CODE + ANSI + 'q'.repeat(16384 - CODE.length - ANSI.length);
const getterArr = [];
Object.defineProperty(getterArr, '0', {
  get() {
    getterCalls++;
    return getterStr;
  },
  enumerable: true,
  configurable: true,
});
getterArr.length = 1;
const gOut = getterArr.join('');
checks.getterOnce = getterCalls === 1 && gOut === getterStr;

let proxyGets = 0;
const proxyTarget = [
  CODE + ANSI + 'w'.repeat(16384 - CODE.length - ANSI.length),
  'x',
];
const proxy = new Proxy(proxyTarget, {
  get(t, p, r) {
    proxyGets++;
    return Reflect.get(t, p, r);
  },
});
const pOut = Array.prototype.join.call(proxy, '');
checks.proxyOut = pOut.length === 16385;

const getterSentinel = new Error('getter sentinel');
let getterThrew = null;
const badArr = [];
Object.defineProperty(badArr, '0', {
  get() {
    throw getterSentinel;
  },
  enumerable: true,
  configurable: true,
});
badArr.length = 1;
try {
  badArr.join('');
} catch (error) {
  getterThrew = error;
}
checks.getterThrowSame = getterThrew === getterSentinel;

const sepSentinel = new Error('separator sentinel');
const sep = {
  toString() {
    throw sepSentinel;
  },
};
let sepThrew = null;
try {
  ['a', 'b'].join(sep);
} catch (error) {
  sepThrew = error;
}
checks.sepThrowSame = sepThrew === sepSentinel;

const proxySentinel = new Error('proxy sentinel');
const throwingProxy = new Proxy(['a', 'b'], {
  get(t, p, r) {
    if (p === '0') throw proxySentinel;
    return Reflect.get(t, p, r);
  },
});
let proxyThrew = null;
try {
  Array.prototype.join.call(throwingProxy, '');
} catch (error) {
  proxyThrew = error;
}
checks.proxyThrowSame = proxyThrew === proxySentinel;

checks.small = [1, , 3].join('-') === '1--3';
console.log(JSON.stringify({
  ok: Object.values(checks).every(Boolean),
  checks,
  getterCalls,
  proxyGets,
}));
"""


class FixtureRun:
    def __init__(self):
        self._tmp = tempfile.TemporaryDirectory(
            prefix="j12-placement-", dir="/tmp/opencode"
        )
        self.tmp = Path(self._tmp.name)
        self.package = self.tmp / "pkg"
        self.package.mkdir()
        (self.package / "app.js").write_text(FIXTURE_APP, encoding="utf-8")
        self.mock = self.tmp / "mock_addon.cjs"
        self.mock.write_text(MOCK_ADDON, encoding="utf-8")
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.report_path = self.tmp / "preload_report.json"
        self.marker_path = self.tmp / "addon_loaded.marker"

    def cleanup(self):
        self._tmp.cleanup()

    def run(self, active: bool, mode: str = "native", addon=None):
        env = {
            "HOME": str(self.home),
            "TMPDIR": str(self.tmp),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
            "MOCK_ADDON_MARKER_FILE": str(self.marker_path),
        }
        argv = [str(ENGINE)]
        if active:
            env.update(
                {
                    "OZMA_J12_PLACEMENT": "1",
                    "COPILOT_RUN_APP": "1",
                    "OZMA_J12_PLACEMENT_FIXTURE_ONLY": "1",
                    "OZMA_J12_PLACEMENT_MODE": mode,
                    "OZMA_J12_PLACEMENT_OUT": str(self.report_path),
                    "OZMA_J12_PACKAGE_ROOT": str(self.package),
                }
            )
            selected_addon = self.mock if addon is None else addon
            if selected_addon is not None:
                env["OZMA_J12_PLACEMENT_ADDON"] = (
                    str(selected_addon)
                    if isinstance(selected_addon, Path)
                    else selected_addon
                )
            argv.extend(["--require", str(PRELOAD)])
        argv.append(str(self.package / "app.js"))
        proc = subprocess.run(
            argv,
            env=env,
            cwd=str(self.package),
            capture_output=True,
            text=True,
            timeout=60,
        )
        report = None
        if self.report_path.is_file():
            report = json.loads(self.report_path.read_text(encoding="utf-8"))
        return proc, report

    def run_custom(self, env_updates: dict, use_preload: bool = True):
        env = {
            "HOME": str(self.home),
            "TMPDIR": str(self.tmp),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
            "MOCK_ADDON_MARKER_FILE": str(self.marker_path),
            "OZMA_J12_PACKAGE_ROOT": str(self.package),
        }
        env.update(env_updates)
        argv = [str(ENGINE)]
        if use_preload:
            argv.extend(["--require", str(PRELOAD)])
        argv.append(str(self.package / "app.js"))
        proc = subprocess.run(
            argv,
            env=env,
            cwd=str(self.package),
            capture_output=True,
            text=True,
            timeout=60,
        )
        report = None
        if self.report_path.is_file():
            report = json.loads(self.report_path.read_text(encoding="utf-8"))
        return proc, report


class FixtureTests(unittest.TestCase):
    def test_native_passthrough_gates_errors_reentry_and_stats(self):
        fixture = FixtureRun()
        try:
            baseline, report0 = fixture.run(False)
            self.assertEqual(baseline.returncode, 0, baseline.stderr)
            self.assertEqual(baseline.stderr, "")
            self.assertIsNone(report0)
            self.assertFalse(fixture.marker_path.exists())
            payload = json.loads(baseline.stdout)
            self.assertTrue(payload["ok"], payload)
            self.assertEqual(payload["getterCalls"], 1)
            self.assertEqual(payload["proxyGets"], 3)

            proc, report = fixture.run(True, "native")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            self.assertEqual(proc.stdout, baseline.stdout)
            self.assertTrue(fixture.marker_path.is_file())
            self.assertIsNotNone(report)
            assert_sanitized(self, report)
            self.assertEqual(
                report["schema"], "ozma-j12-boundaries-placement-preload-v1"
            )
            self.assertTrue(report["enabled"])
            self.assertTrue(report["app_child_detected"])
            self.assertTrue(report["fixture_only_env"])
            self.assertEqual(report["mode"], "native")
            self.assertEqual(
                {
                    key: report["addon"][key]
                    for key in (
                        "configured",
                        "absolute",
                        "loaded",
                        "has_from_string",
                        "has_global_stats",
                        "load_error",
                    )
                },
                {
                    "configured": True,
                    "absolute": True,
                    "loaded": True,
                    "has_from_string": True,
                    "has_global_stats": True,
                    "load_error": False,
                },
            )
            before_stats = report["addon"]["global_stats_before"]
            after_stats = report["addon"]["global_stats_after"]
            delta_stats = report["addon"]["global_stats_delta"]
            self.assertTrue(all(value == 0 for value in before_stats.values()))
            self.assertEqual(delta_stats["from_string_calls"], 8)
            self.assertEqual(delta_stats["from_string_external"], 5)
            self.assertEqual(
                delta_stats["from_string_fallbacks_capacity"], 1
            )
            self.assertEqual(
                delta_stats["from_string_fallbacks_error"], 0
            )
            self.assertEqual(delta_stats["from_string_empty"], 0)
            self.assertEqual(
                delta_stats["from_string_copied_bytes"],
                delta_stats["sealed_copy_bytes"],
            )
            self.assertGreater(delta_stats["sealed_copy_bytes"], 0)
            self.assertEqual(after_stats["from_string_calls"], 8)
            self.assertEqual(after_stats["from_string_external"], 5)
            self.assertEqual(
                report["gate"],
                {
                    "min_utf16_units": 16384,
                    "max_utf16_units": 1000000,
                    "requires_synthetic_code_marker": True,
                    "requires_ansi_formatting": True,
                    "code_marker_length": 13,
                },
            )
            self.assertEqual(
                report["stats"],
                {
                    "observed_join_calls": 13,
                    "non_string_results": 0,
                    "below_min": 2,
                    "above_max": 1,
                    "in_range": 10,
                    "missing_code_marker": 1,
                    "missing_ansi": 1,
                    "eligible_outputs": 8,
                    "addon_attempts": 8,
                    "returned_equal": 6,
                    "misses": 1,
                    "addon_errors": 1,
                    "addon_unavailable": 0,
                    "reentrant_skipped": 1,
                    "postprocess_errors": 0,
                    "native_backed_confirmed": 5,
                    "capacity_fallbacks_confirmed": 1,
                    "error_fallbacks_confirmed": 0,
                    "empty_fallbacks_confirmed": 0,
                    "unclassified_addon_calls": 1,
                },
            )
            self.assertEqual(
                delta_stats["from_string_calls"],
                report["stats"]["addon_attempts"],
            )
            self.assertEqual(
                delta_stats["from_string_external"],
                report["stats"]["native_backed_confirmed"],
            )
            self.assertEqual(
                delta_stats["from_string_fallbacks_capacity"],
                report["stats"]["capacity_fallbacks_confirmed"],
            )
            self.assertEqual(
                report["integrity"],
                {
                    "content_retained": False,
                    "arguments_retained": False,
                    "receiver_inspected": False,
                    "getters_or_proxies_reinvoked": False,
                    "original_invoked_once_per_call": True,
                    "errors_propagated_unchanged": True,
                },
            )
        finally:
            fixture.cleanup()

    def test_count_only_no_addon_load(self):
        fixture = FixtureRun()
        try:
            baseline, _ = fixture.run(False)
            self.assertEqual(baseline.returncode, 0, baseline.stderr)
            proc, report = fixture.run(True, "count-only", addon="")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            self.assertEqual(proc.stdout, baseline.stdout)
            self.assertFalse(fixture.marker_path.exists())
            self.assertIsNotNone(report)
            assert_sanitized(self, report)
            self.assertEqual(report["mode"], "count-only")
            self.assertEqual(
                report["addon"],
                {
                    "configured": False,
                    "absolute": False,
                    "loaded": False,
                    "has_from_string": False,
                    "has_global_stats": False,
                    "load_error": False,
                    "global_stats_before": None,
                    "global_stats_after": None,
                    "global_stats_delta": None,
                },
            )
            self.assertEqual(
                report["stats"],
                {
                    "observed_join_calls": 13,
                    "non_string_results": 0,
                    "below_min": 2,
                    "above_max": 1,
                    "in_range": 10,
                    "missing_code_marker": 1,
                    "missing_ansi": 1,
                    "eligible_outputs": 8,
                    "addon_attempts": 0,
                    "returned_equal": 0,
                    "misses": 0,
                    "addon_errors": 0,
                    "addon_unavailable": 0,
                    "reentrant_skipped": 0,
                    "postprocess_errors": 0,
                    "native_backed_confirmed": 0,
                    "capacity_fallbacks_confirmed": 0,
                    "error_fallbacks_confirmed": 0,
                    "empty_fallbacks_confirmed": 0,
                    "unclassified_addon_calls": 0,
                },
            )
        finally:
            fixture.cleanup()

    def test_relative_addon_path_fails_closed(self):
        fixture = FixtureRun()
        try:
            baseline, _ = fixture.run(False)
            proc, report = fixture.run(True, "native", addon="mock_addon.cjs")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            self.assertEqual(proc.stdout, baseline.stdout)
            self.assertFalse(fixture.marker_path.exists())
            self.assertIsNotNone(report)
            assert_sanitized(self, report)
            self.assertEqual(report["mode"], "native")
            self.assertEqual(
                {
                    key: report["addon"][key]
                    for key in (
                        "configured",
                        "absolute",
                        "loaded",
                        "has_from_string",
                        "has_global_stats",
                        "load_error",
                        "global_stats_before",
                        "global_stats_after",
                        "global_stats_delta",
                    )
                },
                {
                    "configured": True,
                    "absolute": False,
                    "loaded": False,
                    "has_from_string": False,
                    "has_global_stats": False,
                    "load_error": True,
                    "global_stats_before": None,
                    "global_stats_after": None,
                    "global_stats_delta": None,
                },
            )
            self.assertEqual(report["stats"]["eligible_outputs"], 8)
            self.assertEqual(report["stats"]["addon_attempts"], 0)
            self.assertEqual(report["stats"]["addon_unavailable"], 8)
            self.assertEqual(report["stats"]["returned_equal"], 0)
            self.assertEqual(report["stats"]["misses"], 0)
        finally:
            fixture.cleanup()

    def test_inert_gates_do_not_wrap_report_or_load_addon(self):
        cases = [
            {
                "OZMA_J12_PLACEMENT": "1",
                "OZMA_J12_PLACEMENT_FIXTURE_ONLY": "1",
                "OZMA_J12_PLACEMENT_MODE": "native",
                "OZMA_J12_PLACEMENT_OUT": "REPORT",
                "OZMA_J12_PLACEMENT_ADDON": "ADDON",
            },
            {
                "COPILOT_RUN_APP": "1",
                "OZMA_J12_PLACEMENT": "1",
                "OZMA_J12_PLACEMENT_MODE": "native",
                "OZMA_J12_PLACEMENT_OUT": "REPORT",
                "OZMA_J12_PLACEMENT_ADDON": "ADDON",
            },
            {
                "COPILOT_RUN_APP": "1",
                "OZMA_J12_PLACEMENT_FIXTURE_ONLY": "1",
                "OZMA_J12_PLACEMENT_MODE": "native",
                "OZMA_J12_PLACEMENT_OUT": "REPORT",
                "OZMA_J12_PLACEMENT_ADDON": "ADDON",
            },
            {
                "COPILOT_RUN_APP": "1",
                "OZMA_J12_PLACEMENT": "1",
                "OZMA_J12_PLACEMENT_FIXTURE_ONLY": "1",
                "OZMA_J12_PLACEMENT_MODE": "other",
                "OZMA_J12_PLACEMENT_OUT": "REPORT",
                "OZMA_J12_PLACEMENT_ADDON": "ADDON",
            },
        ]
        for index, case in enumerate(cases):
            with self.subTest(index=index):
                fixture = FixtureRun()
                try:
                    baseline, _ = fixture.run(False)
                    replacements = {
                        "REPORT": str(fixture.report_path),
                        "ADDON": str(fixture.mock),
                    }
                    env = {
                        key: replacements.get(value, value)
                        for key, value in case.items()
                    }
                    proc, report = fixture.run_custom(env, use_preload=True)
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    self.assertEqual(proc.stderr, "")
                    self.assertEqual(proc.stdout, baseline.stdout)
                    self.assertIsNone(report)
                    self.assertFalse(fixture.report_path.exists())
                    self.assertFalse(fixture.marker_path.exists())
                finally:
                    fixture.cleanup()


class CliAndIntegrationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.policy = base.enforce_network_policy()

    def test_cli_requires_absolute_addon_and_net_policy(self):
        runner = str(ROOT / "run_placement.py")
        for args in (
            ["--mode", "native"],
            ["--mode", "pair"],
            ["--mode", "native", "--addon", "relative/strings.node"],
            ["--mode", "pair", "--addon", "relative/strings.node"],
        ):
            proc = subprocess.run(
                [sys.executable, runner, "--in-netns", *args],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("addon", proc.stderr.lower())
        proc = subprocess.run(
            [
                sys.executable,
                runner,
                "--in-netns",
                "--net-check-only",
            ],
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

    def test_pair_cli_with_mock_addon(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-placement-pair-", dir="/tmp/opencode"
        ) as tmp_str:
            tmp = Path(tmp_str)
            mock = tmp / "mock_addon.cjs"
            mock.write_text(MOCK_ADDON, encoding="utf-8")
            output = tmp / "pair.json"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "run_placement.py"),
                    "--in-netns",
                    "--mode",
                    "pair",
                    "--addon",
                    str(mock),
                    "--turns",
                    "1",
                    "--lines",
                    "3",
                    "--settle",
                    "0.02",
                    "--output",
                    str(output),
                ],
                capture_output=True,
                text=True,
                timeout=180,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
            self.assertTrue(output.is_file())
            text = output.read_text(encoding="utf-8")
            assert_sanitized(self, text)
            report = json.loads(text)
            self.assertEqual(report["mode"], "pair")
            self.assertEqual(report["status"], "finished")
            self.assertTrue(report["completion_checks"]["ok"])
            self.assertTrue(report["inputs_unchanged"])
            self.assertTrue(report["addon_argument_absolute"])
            self.assertEqual(report["pairs_requested"], 1)
            self.assertEqual(report["turns_requested"], 1)
            self.assertEqual(len(report["pairs"]), 1)
            pair = report["pairs"][0]
            self.assertEqual(pair["arm_order"], ["control", "native"])
            self.assertTrue(pair["control"]["completed"])
            self.assertTrue(pair["native"]["completed"])
            self.assertFalse(pair["control"]["preload"]["enabled"])
            self.assertTrue(pair["native"]["preload"]["enabled"])
            self.assertTrue(pair["native_ready"])
            self.assertTrue(pair["marker_parity"]["ok"])
            self.assertTrue(report["summary"]["all_pairs_valid"])
            self.assertTrue(report["summary"]["marker_parity_all"])
            self.assertTrue(report["summary"]["native_ready_all"])
            native_obs = pair["native_observations"]
            self.assertEqual(native_obs["mode"], "native")
            self.assertTrue(native_obs["addon"]["loaded"])
            self.assertTrue(native_obs["addon"]["has_from_string"])
            self.assertTrue(native_obs["addon"]["has_global_stats"])
            self.assertEqual(native_obs["stats"]["postprocess_errors"], 0)
            self.assertEqual(
                native_obs["addon"]["global_stats_delta"]["from_string_calls"],
                native_obs["stats"]["addon_attempts"],
            )
            obs_summary = report["summary"]["native_observations_summary"]
            self.assertTrue(obs_summary["addon_loaded_all"])
            self.assertTrue(obs_summary["has_global_stats_all"])
            self.assertTrue(obs_summary["addon_attempts_match_global_calls_all"])
            self.assertTrue(
                obs_summary["native_backed_match_global_external_all"]
            )
            self.assertIn("descriptive_native_minus_control", pair)
            self.assertIn("no benefit", report["summary"]["descriptive_note"])
            self.assertIn(
                "peak_adjusted_total_bytes_delta_native_minus_control",
                pair["descriptive_native_minus_control"],
            )
            for side in ("control", "native"):
                arm = pair[side]
                self.assertEqual(arm["counts"]["provider_request_count"], 1)
                self.assertEqual(arm["counts"]["server_response_count"], 1)
                self.assertEqual(arm["close"]["method"], "/exit")
                self.assertTrue(arm["close"]["clean"])
                self.assertTrue(arm["workspace"]["disposable_cleaned"])
                self.assertFalse(arm["workspace"]["trusted_folder_persisted"])
                self.assertTrue(arm["workspace"]["workdir_unchanged"])
                row = arm["rows"][0]
                self.assertEqual(len(row), len(arm["row_fields"]))
                self.assertEqual(
                    row[16],
                    row[9] * 1024 + row[14] - row[12] * 1024,
                )
            self.assertNotIn(str(mock), text)
            self.assertNotIn(str(tmp), text)


class StoredResultsTests(unittest.TestCase):
    def test_count_only_smoke_results(self):
        path = RESULTS / "count_only_smoke.json"
        self.assertTrue(path.is_file())
        text = path.read_text(encoding="utf-8")
        assert_sanitized(self, text)
        report = json.loads(text)
        self.assertEqual(report["mode"], "count-only")
        self.assertEqual(report["status"], "finished")
        self.assertTrue(report["completion_checks"]["ok"])
        self.assertTrue(report["inputs_unchanged"])
        self.assertFalse(report["addon_argument_absolute"])
        self.assertEqual(report["turns_requested"], 20)
        self.assertEqual(report["lines_per_response"], 1000)
        self.assertEqual(
            report["preload"]["file_sha256"], sha256_file(PRELOAD)
        )
        self.assertEqual(
            report["package"]["loader_sha256"], EXPECTED_HASHES["npm-loader.js"]
        )
        self.assertEqual(
            report["package"]["index_sha256"], EXPECTED_HASHES["index.js"]
        )
        self.assertEqual(
            report["package"]["app_sha256"], EXPECTED_HASHES["app.js"]
        )
        self.assertTrue(report["package"]["tree_sha256_before"] == report["package"]["tree_sha256_after"])
        self.assertEqual(report["package"]["file_count"], 316)
        self.assertEqual(report["engine"]["runtime_version"], "v24.22.1")
        arm = report["arm"]
        self.assertTrue(arm["completed"])
        self.assertEqual(arm["turns_completed"], 20)
        self.assertEqual(len(arm["rows"]), 20)
        counts = arm["counts"]
        self.assertEqual(counts["provider_request_count"], 20)
        self.assertEqual(counts["server_response_count"], 20)
        self.assertEqual(counts["matched_completion_response_count"], 20)
        self.assertEqual(counts["extra_provider_request_count"], 0)
        self.assertTrue(counts["request_count_ok"])
        self.assertTrue(counts["response_count_ok"])
        self.assertTrue(counts["output_marker_count_ok"])
        self.assertEqual(arm["missing_marker_count"], 0)
        self.assertEqual(arm["close"]["method"], "/exit")
        self.assertTrue(arm["close"]["clean"])
        self.assertEqual(arm["close"]["exit_status"], 0)
        self.assertIsNone(arm["close"]["signal"])
        self.assertTrue(arm["workspace"]["empty_at_start"])
        self.assertTrue(arm["workspace"]["session_only_folder_confirmation"])
        self.assertTrue(arm["workspace"]["workdir_unchanged"])
        self.assertFalse(arm["workspace"]["trusted_folder_persisted"])
        self.assertTrue(arm["workspace"]["disposable_cleaned"])
        self.assertEqual(
            arm["credentials"],
            {
                "github_token_env": False,
                "provider_api_key_env": False,
                "provider_bearer_token_env": False,
            },
        )
        self.assertEqual(arm["tool_grants"], [])
        network = report["network"]
        self.assertEqual(network["interfaces"], ["lo"])
        self.assertFalse(network["default_route_present"])
        self.assertEqual(network["loopback_connect"], "allowed")
        self.assertEqual(network["external_connect"], "denied")
        self.assertFalse(network["credentials_in_child_env"])
        self.assertFalse(network["ambient_env_forwarded"])
        pre = report["observations"]
        self.assertIsNotNone(pre)
        self.assertEqual(pre["schema"], "ozma-j12-boundaries-placement-preload-v1")
        self.assertTrue(pre["enabled"])
        self.assertTrue(pre["app_child_detected"])
        self.assertTrue(pre["fixture_only_env"])
        self.assertEqual(pre["mode"], "count-only")
        self.assertFalse(pre["addon"]["loaded"])
        self.assertFalse(pre["addon"]["has_from_string"])
        self.assertFalse(pre["addon"]["has_global_stats"])
        self.assertIsNone(pre["addon"]["global_stats_before"])
        self.assertIsNone(pre["addon"]["global_stats_after"])
        self.assertIsNone(pre["addon"]["global_stats_delta"])
        stats = pre["stats"]
        self.assertGreater(stats["observed_join_calls"], 0)
        self.assertGreater(stats["eligible_outputs"], 0)
        self.assertGreater(stats["in_range"], stats["missing_code_marker"])
        self.assertGreaterEqual(stats["missing_ansi"], 0)
        self.assertEqual(stats["above_max"], 0)
        self.assertEqual(stats["returned_equal"], 0)
        self.assertEqual(stats["addon_attempts"], 0)
        self.assertEqual(stats["misses"], 0)
        self.assertEqual(stats["addon_errors"], 0)
        self.assertEqual(stats["reentrant_skipped"], 0)
        self.assertEqual(stats["postprocess_errors"], 0)
        self.assertEqual(stats["native_backed_confirmed"], 0)
        self.assertEqual(stats["capacity_fallbacks_confirmed"], 0)
        self.assertEqual(stats["error_fallbacks_confirmed"], 0)
        self.assertEqual(stats["empty_fallbacks_confirmed"], 0)
        self.assertEqual(stats["unclassified_addon_calls"], 0)
        summary = report["observations_summary"]
        self.assertFalse(summary["addon_loaded"])
        self.assertEqual(summary["native_backed_confirmed"], 0)
        self.assertFalse(summary["addon_attempts_match_global_calls"])
        self.assertFalse(pre["integrity"]["content_retained"])
        self.assertFalse(pre["integrity"]["arguments_retained"])
        self.assertFalse(pre["integrity"]["receiver_inspected"])
        self.assertFalse(pre["integrity"]["getters_or_proxies_reinvoked"])
        self.assertTrue(pre["integrity"]["original_invoked_once_per_call"])
        self.assertTrue(pre["integrity"]["errors_propagated_unchanged"])
        for arm_key in (
            "peak_pss_kib",
            "last_turn_pss_kib",
            "peak_rss_kib",
            "peak_pss_shmem_kib",
            "last_turn_pss_shmem_kib",
            "peak_sealed_memfd_mapped_bytes",
            "last_turn_sealed_memfd_mapped_bytes",
            "peak_adjusted_total_bytes",
            "last_turn_adjusted_total_bytes",
        ):
            self.assertIn(arm_key, arm)
        for row in arm["rows"]:
            self.assertEqual(len(row), len(arm["row_fields"]))
            self.assertTrue(row[1])
            self.assertTrue(row[4])
            self.assertTrue(row[7])
            self.assertTrue(row[8])
            self.assertEqual(row[14], 0)
            self.assertEqual(
                row[16],
                row[9] * 1024 + row[14] - row[12] * 1024,
            )

    def test_pair_forward_and_reversed_results(self):
        for name, expected_order in (
            ("placement_pair_forward.json", ["control", "native"]),
            ("placement_pair_reversed.json", ["native", "control"]),
        ):
            with self.subTest(file=name):
                path = RESULTS / name
                self.assertTrue(path.is_file(), f"missing {path}")
                text = path.read_text(encoding="utf-8")
                assert_sanitized(self, text)
                report = json.loads(text)
                self.assertEqual(report["mode"], "pair")
                self.assertEqual(report["status"], "finished")
                self.assertTrue(report["completion_checks"]["ok"])
                self.assertEqual(report["completion_checks"]["errors"], [])
                self.assertTrue(report["inputs_unchanged"])
                self.assertTrue(report["addon_argument_absolute"])
                self.assertEqual(report["turns_requested"], 25)
                self.assertEqual(report["lines_per_response"], 1000)
                self.assertEqual(report["pairs_requested"], 1)
                self.assertEqual(len(report["pairs"]), 1)
                self.assertEqual(report["package"]["version"], "1.0.63")
                self.assertEqual(
                    report["package"]["loader_sha256"],
                    EXPECTED_HASHES["npm-loader.js"],
                )
                self.assertEqual(
                    report["package"]["index_sha256"],
                    EXPECTED_HASHES["index.js"],
                )
                self.assertEqual(
                    report["package"]["app_sha256"],
                    EXPECTED_HASHES["app.js"],
                )
                self.assertEqual(
                    report["package"]["tree_sha256_before"],
                    report["package"]["tree_sha256_after"],
                )
                self.assertEqual(report["package"]["file_count"], 316)
                self.assertEqual(report["engine"]["runtime_version"], "v24.22.1")
                network = report["network"]
                self.assertEqual(network["interfaces"], ["lo"])
                self.assertFalse(network["default_route_present"])
                self.assertEqual(network["loopback_connect"], "allowed")
                self.assertEqual(network["external_connect"], "denied")
                self.assertFalse(network["credentials_in_child_env"])
                self.assertFalse(network["ambient_env_forwarded"])
                pair = report["pairs"][0]
                self.assertEqual(pair["arm_order"], expected_order)
                self.assertTrue(pair["marker_parity"]["ok"])
                self.assertTrue(all(pair["marker_parity"]["checks"].values()))
                self.assertTrue(pair["native_ready"])
                self.assertEqual(pair["marker_parity"]["mismatch_turns"], [])
                for side in ("control", "native"):
                    arm = pair[side]
                    self.assertTrue(arm["completed"])
                    self.assertEqual(arm["turns_requested"], 25)
                    self.assertEqual(arm["turns_completed"], 25)
                    self.assertEqual(len(arm["rows"]), 25)
                    self.assertEqual(len(arm["row_fields"]), 18)
                    counts = arm["counts"]
                    self.assertEqual(counts["provider_request_count"], 25)
                    self.assertEqual(counts["server_response_count"], 25)
                    self.assertEqual(
                        counts["matched_completion_response_count"], 25
                    )
                    self.assertEqual(
                        counts["extra_provider_request_count"], 0
                    )
                    self.assertTrue(counts["request_count_ok"])
                    self.assertTrue(counts["response_count_ok"])
                    self.assertTrue(counts["output_marker_count_ok"])
                    self.assertEqual(arm["missing_marker_count"], 0)
                    self.assertEqual(arm["close"]["method"], "/exit")
                    self.assertTrue(arm["close"]["clean"])
                    self.assertEqual(arm["close"]["exit_status"], 0)
                    self.assertIsNone(arm["close"]["signal"])
                    ws = arm["workspace"]
                    self.assertTrue(ws["empty_at_start"])
                    self.assertTrue(ws["session_only_folder_confirmation"])
                    self.assertTrue(ws["workdir_unchanged"])
                    self.assertFalse(ws["trusted_folder_persisted"])
                    self.assertTrue(ws["disposable_cleaned"])
                    self.assertEqual(
                        arm["credentials"],
                        {
                            "github_token_env": False,
                            "provider_api_key_env": False,
                            "provider_bearer_token_env": False,
                        },
                    )
                    self.assertEqual(arm["tool_grants"], [])
                    self.assertGreater(arm["elapsed_s"], 0)
                    self.assertGreater(arm["peak_pss_kib"], 0)
                    for row in arm["rows"]:
                        self.assertEqual(len(row), 18)
                        self.assertTrue(row[1])
                        self.assertTrue(row[4])
                        self.assertTrue(row[7])
                        self.assertTrue(row[8])
                        self.assertEqual(
                            row[16],
                            row[9] * 1024 + row[14] - row[12] * 1024,
                        )
                    if side == "control":
                        self.assertEqual(arm["peak_sealed_memfd_mapped_bytes"], 0)
                        self.assertEqual(arm["peak_pss_shmem_kib"], 0)
                    else:
                        self.assertGreater(
                            arm["peak_sealed_memfd_mapped_bytes"], 0
                        )
                        self.assertGreater(arm["peak_pss_shmem_kib"], 0)
                summary = report["summary"]
                self.assertTrue(summary["all_pairs_valid"])
                self.assertTrue(summary["marker_parity_all"])
                self.assertTrue(summary["native_ready_all"])
                self.assertIn("no benefit", summary["descriptive_note"])
                deltas = summary["descriptive_deltas"]
                for key in (
                    "elapsed_s_delta_native_minus_control",
                    "peak_pss_kib_delta_native_minus_control",
                    "last_turn_pss_kib_delta_native_minus_control",
                    "peak_rss_kib_delta_native_minus_control",
                    "peak_pss_shmem_kib_delta_native_minus_control",
                    "peak_sealed_memfd_mapped_bytes_delta_native_minus_control",
                    "peak_adjusted_total_bytes_delta_native_minus_control",
                    "last_turn_adjusted_total_bytes_delta_native_minus_control",
                ):
                    self.assertIn(key, deltas)
                    self.assertIsInstance(deltas[key], (int, float))
                obs = summary["native_observations_summary"]
                self.assertTrue(obs["addon_loaded_all"])
                self.assertTrue(obs["has_from_string_all"])
                self.assertTrue(obs["has_global_stats_all"])
                self.assertTrue(obs["addon_attempts_match_global_calls_all"])
                self.assertTrue(
                    obs["native_backed_match_global_external_all"]
                )
                self.assertTrue(
                    obs["capacity_fallbacks_match_global_capacity_all"]
                )
                self.assertEqual(obs["addon_errors"], 0)
                self.assertEqual(obs["misses"], 0)
                self.assertEqual(obs["postprocess_errors"], 0)
                self.assertEqual(obs["reentrant_skipped"], 0)
                self.assertGreater(obs["eligible_outputs"], 0)
                self.assertEqual(obs["eligible_outputs"], obs["addon_attempts"])
                self.assertEqual(obs["returned_equal"], obs["addon_attempts"])
                self.assertGreater(obs["native_backed_confirmed"], 0)
                self.assertGreater(obs["capacity_fallbacks_confirmed"], 0)
                self.assertEqual(
                    obs["native_backed_confirmed"]
                    + obs["capacity_fallbacks_confirmed"]
                    + obs["error_fallbacks_confirmed"]
                    + obs["empty_fallbacks_confirmed"]
                    + obs["unclassified_addon_calls"]
                    + obs["addon_errors"],
                    obs["addon_attempts"],
                )
                delta = obs["global_stats_delta"]
                self.assertEqual(
                    delta["from_string_calls"], obs["addon_attempts"]
                )
                self.assertEqual(
                    delta["from_string_external"],
                    obs["native_backed_confirmed"],
                )
                self.assertEqual(
                    delta["from_string_fallbacks_capacity"],
                    obs["capacity_fallbacks_confirmed"],
                )
                self.assertEqual(delta["from_string_fallbacks_error"], 0)
                self.assertEqual(delta["from_string_empty"], 0)
                self.assertEqual(
                    delta["sealed_copy_bytes"],
                    delta["from_string_copied_bytes"],
                )
                self.assertGreater(delta["sealed_copy_bytes"], 0)
                self.assertGreater(delta["mapped_bytes"], 0)
                self.assertEqual(
                    delta["live_backings"] + delta["unmapped_backings"],
                    delta["total_backings"],
                )
                self.assertLessEqual(delta["live_backings"], 64)
                self.assertEqual(
                    delta["live_backings"], delta["live_external"]
                )
                self.assertEqual(
                    pair["native_observations"]["addon"]["global_stats_after"][
                        "live_backings"
                    ],
                    delta["live_backings"],
                )

    def test_memory_accounting_formula(self):
        import psutil

        sample = rp.whole_tree_memory(psutil.Process())
        self.assertGreater(sample["processes"], 0)
        self.assertGreater(sample["pss_kib"], 0)
        self.assertGreaterEqual(sample["pss_shmem_kib"], 0)
        self.assertGreaterEqual(sample["sealed_memfd_mapped_bytes"], 0)
        self.assertEqual(
            sample["adjusted_total_bytes"],
            sample["pss_kib"] * 1024
            + sample["sealed_memfd_mapped_bytes"]
            - sample["pss_shmem_kib"] * 1024,
        )
        self.assertEqual(
            sample["sealed_memfd_uncharged_bytes"],
            max(
                0,
                sample["sealed_memfd_mapped_bytes"]
                - sample["pss_shmem_kib"] * 1024,
            ),
        )

    def test_pinned_upstream_and_preload_hashes(self):
        upstream = (
            ROOT.parents[2] / "session" / "newer" / "pty_engine24.py"
        ).resolve(strict=True)
        self.assertEqual(sha256_file(upstream), REUSED_PTY_ENGINE24_SHA256)
        self.assertTrue(PRELOAD.is_file())


if __name__ == "__main__":
    ensure_netns()
    sys.argv = [arg for arg in sys.argv if arg != "--in-netns"]
    unittest.main(verbosity=2)
