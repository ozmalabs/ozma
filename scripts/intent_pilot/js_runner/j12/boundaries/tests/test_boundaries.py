#!/usr/bin/env python3
"""Stdlib-driven tests for the J12 boundaries preload and pinned PTY results.

Runs itself inside a disposable private user/network namespace (`unshare -Urn`)
with no ambient environment, no credentials and no tool grants. Fixture tests
write only under disposable directories and assert metadata-only output.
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

TESTS = Path(__file__).resolve().parent
ROOT = TESTS.parent
sys.path.insert(0, str(ROOT))
import run_boundaries as rb  # noqa: E402
import pty_engine24 as base  # noqa: E402

PRELOAD = ROOT / "boundaries_preload.cjs"
RESULTS = ROOT / "results"
ENGINE = rb.DEFAULT_ENGINE
PACKAGE = rb.DEFAULT_PACKAGE
REUSED_PTY_ENGINE24_SHA256 = (
    "c9b70483504628ee3d18fd9e0c583ed8f54f6376962e14957756920c70d2f7d8"
)
EXPECTED_HASHES = {
    "npm-loader.js": "75608f8c286d520a1bec7296bcfbf3e19bc65a65d4ee75744ef0fc28325e479b",
    "index.js": "b2904b2bf518a96c1bd2222b1419fbee0214820534db430c8dac48849baa934d",
    "app.js": "4e546b0f9bd7fefaf70613fa6ab6fa970bef0690694a0e6d7a80791b8a0abc03",
}
FORBIDDEN_PATTERNS = [
    r"/tmp/",
    r"/home/",
    r"/applications/",
    r"Bearer\s",
    r"HOME=",
    r"ozma-js-newer",
    r"ozma-engine24",
    r"const record_",
    r"```ts",
    r"generate a sample",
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


def assert_sanitized(test: unittest.TestCase, obj: object) -> None:
    text = obj if isinstance(obj, str) else json.dumps(obj, sort_keys=True)
    for pattern in FORBIDDEN_PATTERNS:
        test.assertIsNone(re.search(pattern, text), f"forbidden pattern: {pattern}")


FIXTURE_APP = r"""
'use strict';
const dep = require('./dep.js');
const secret = 'J12SECRET-CONTENT-' + 'Ab9-_'.repeat(4000);
const below = 'b'.repeat(16383);
const exact = 'c'.repeat(16384);
const belowOut = below.slice(0);
const exactOut = exact.slice(0);
const smallSub = below.substring(0);
const exactSub = 'd'.repeat(16384).substring(0);
const repeated1 = secret.slice(0);
const repeated2 = secret.slice(0);
const depOut = dep.make(secret);
const obj = {
  code: 'const record_1_1 = {name:"sample"};',
  fence: '```ts',
  end: 'ENDREPLY0001',
  prompt: 'CTXMARK_0001',
  data: secret,
};
const json1 = JSON.stringify(obj);
const json2 = JSON.stringify(obj);
const parsed = JSON.parse(json1);
const buf = Buffer.from(json1, 'utf8');
const bufBack = buf.toString('utf8');
const decoded = new TextDecoder().decode(buf);
const enc = new TextEncoder().encode(json1);
const sBuf = Buffer.from(repeated1, 'utf8');
const sBack = sBuf.toString('utf8');
const checks = {};
checks.sliceBelow = belowOut.length === 16383 && belowOut === below;
checks.sliceExact = exactOut === exact;
checks.substring = exactSub === 'd'.repeat(16384) && smallSub === below;
checks.jsonRoundTrip = parsed.data === secret && parsed.code === obj.code;
checks.jsonDuplicate = json1 === json2 && json2.length > 16384;
checks.buffer = bufBack === json1 && sBack === repeated1;
checks.decode = decoded === json1;
checks.encode = enc.length === Buffer.byteLength(json1);
checks.join = [1, , 3].join('-') === '1--3';
checks.jsonUndefined = JSON.stringify(undefined) === undefined;
checks.jsonSpacing =
  JSON.stringify({a: 1}, null, 2) === '{\n  "a": 1\n}';
checks.jsonReviver =
  JSON.parse('[1,2]', (k, v) => (typeof v === 'number' ? v * 2 : v))[1] === 4;
let cycle = {};
cycle.self = cycle;
let cycleThrew = false;
try {
  JSON.stringify(cycle);
} catch (error) {
  cycleThrew = error instanceof TypeError;
}
checks.cycle = cycleThrew;
let badJson = false;
try {
  JSON.parse('{');
} catch (error) {
  badJson = error instanceof SyntaxError;
}
checks.parseError = badJson;
let toJsonCalls = 0;
checks.toJson =
  JSON.stringify({
    toJSON() {
      toJsonCalls += 1;
      return {x: 1};
    },
  }) === '{"x":1}' && toJsonCalls === 1;
checks.sliceThis = String.prototype.slice.call('abcdef', -2) === 'ef';
checks.bufferHex = Buffer.from('hé', 'utf8').toString('hex') === '68c3a9';
checks.decodeUtf8 =
  new TextDecoder('utf-8').decode(Buffer.from('hé', 'utf8')) === 'hé';
let bigintThrew = false;
try {
  JSON.stringify(1n);
} catch (error) {
  bigintThrew = error instanceof TypeError;
}
checks.bigintThrow = bigintThrew;
checks.dep = depOut.length === secret.length + 2;
console.log(JSON.stringify({ok: Object.values(checks).every(Boolean), checks}));
"""

FIXTURE_DEP = r"""
'use strict';
exports.make = function make(secret) {
  return JSON.stringify(secret);
};
"""


class FixtureTests(unittest.TestCase):
    def run_fixture(
        self, tmp: Path, instrumented: bool, child_flag: bool
    ) -> tuple[subprocess.CompletedProcess, Path]:
        package = tmp / "pkg"
        package.mkdir(exist_ok=True)
        (package / "app.js").write_text(FIXTURE_APP, encoding="utf-8")
        (package / "dep.js").write_text(FIXTURE_DEP, encoding="utf-8")
        home = tmp / "home"
        home.mkdir(exist_ok=True)
        out = tmp / "preload_report.json"
        env = {
            "HOME": str(home),
            "TMPDIR": str(tmp),
            "PATH": "/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "TERM": "xterm-256color",
        }
        argv = [str(ENGINE)]
        if instrumented:
            env["OZMA_J12_BOUNDARIES"] = "1"
            env["OZMA_J12_ATTRIBUTION"] = "1"
            env["OZMA_J12_PACKAGE_ROOT"] = str(package)
            env["OZMA_J12_OUT"] = str(out)
            if child_flag:
                env["COPILOT_RUN_APP"] = "1"
            else:
                env["OZMA_J12_ALLOW_NON_CHILD"] = "1"
            argv.extend(["--require", str(PRELOAD)])
        argv.append(str(package / "app.js"))
        proc = subprocess.run(
            argv,
            env=env,
            cwd=str(package),
            capture_output=True,
            text=True,
            timeout=60,
        )
        return proc, out

    def test_transparent_bounded_metadata_and_callers(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-fixture-", dir="/tmp/opencode"
        ) as tmp_str:
            tmp = Path(tmp_str)
            baseline, baseline_out = self.run_fixture(tmp, False, False)
            self.assertEqual(baseline.returncode, 0, baseline.stderr)
            self.assertEqual(baseline.stderr, "")
            self.assertFalse(baseline_out.exists())
            payload = json.loads(baseline.stdout)
            self.assertTrue(payload["ok"], payload)

        with tempfile.TemporaryDirectory(
            prefix="j12-fixture-", dir="/tmp/opencode"
        ) as tmp_str:
            tmp = Path(tmp_str)
            baseline = self.run_fixture(tmp, False, False)[0]
            proc, out = self.run_fixture(tmp, True, True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            self.assertEqual(proc.stdout, baseline.stdout)
            self.assertTrue(out.is_file())
            report_text = out.read_text(encoding="utf-8")
            self.assertNotIn("J12SECRET-CONTENT", report_text)
            self.assertNotIn("const record_1_1", report_text)
            self.assertNotIn("ENDREPLY0001", report_text)
            self.assertNotIn("CTXMARK_0001", report_text)
            report = json.loads(report_text)
            assert_sanitized(self, report_text)
            self.assertEqual(report["schema"], "ozma-j12-boundaries-preload-v1")
            self.assertTrue(report["app_child_detected"])
            self.assertTrue(report["caller_attribution_enabled"])
            self.assertTrue(report["caller_attribution_available"])
            self.assertEqual(report["threshold_utf16_code_units"], 16384)
            self.assertFalse(report["content_retained"])
            self.assertFalse(report["arguments_retained"])
            self.assertFalse(report["env_or_paths_retained"])
            self.assertEqual(len(report["ops_wrapped"]), 11)
            self.assertEqual(report["ops_failed"], [])
            self.assertLessEqual(
                report["digest_table"]["entries"],
                report["limits"]["max_digest_entries"],
            )
            self.assertEqual(report["digest_table"]["overflow_events"], 0)
            self.assertLessEqual(
                len(report["repeat_digest_groups"]),
                report["limits"]["max_repeat_groups"],
            )
            ops = report["operations"]

            substring = ops["String.prototype.substring"]
            self.assertEqual(substring["large_string_outputs"], 1)
            self.assertEqual(substring["large_outputs_primitive_string_this"], 1)
            self.assertEqual(
                substring["large_outputs_args_undefined_or_integer"], 1
            )
            self.assertEqual(substring["callers"]["app_js"], 1)
            self.assertEqual(substring["markers"]["generated_code"], 0)
            self.assertEqual(substring["retention_potential"], "low")

            joined = ops["Array.prototype.join"]
            self.assertEqual(joined["large_string_outputs"], 0)

            slice_op = ops["String.prototype.slice"]
            self.assertGreaterEqual(slice_op["large_string_outputs"], 3)
            self.assertEqual(
                slice_op["callers"]["app_js"],
                slice_op["large_string_outputs"],
            )
            self.assertEqual(
                slice_op["large_outputs_primitive_string_this"],
                slice_op["large_string_outputs"],
            )
            self.assertEqual(
                slice_op["large_outputs_args_undefined_or_integer"],
                slice_op["large_string_outputs"],
            )
            self.assertGreaterEqual(slice_op["repeat_digest_outputs"], 1)
            self.assertNotEqual(slice_op["retention_potential"], "low")

            stringify = ops["JSON.stringify"]
            self.assertGreaterEqual(stringify["large_string_outputs"], 3)
            self.assertGreaterEqual(stringify["callers"]["app_js"], 2)
            self.assertGreaterEqual(stringify["callers"]["dependencies"], 1)
            for key in ("generated_code", "fence", "end_marker", "prompt_marker"):
                self.assertGreaterEqual(stringify["markers"][key], 2)
            self.assertGreaterEqual(stringify["repeat_digest_outputs"], 1)
            self.assertGreaterEqual(stringify["output_reused_as_input"], 1)
            self.assertEqual(stringify["retention_potential"], "high")

            parse = ops["JSON.parse"]
            self.assertEqual(parse["large_string_outputs"], 0)
            self.assertGreaterEqual(parse["large_input_calls"], 1)
            self.assertGreaterEqual(parse["string_input_reobserved"], 1)

            from_buf = ops["Buffer.from"]
            self.assertGreaterEqual(from_buf["large_input_calls"], 2)
            self.assertGreaterEqual(from_buf["string_input_reobserved"], 2)
            self.assertGreaterEqual(from_buf["large_binary_outputs"], 2)
            to_string = ops["Buffer.prototype.toString"]
            self.assertGreaterEqual(to_string["large_string_outputs"], 2)
            self.assertGreaterEqual(to_string["large_binary_input_calls"], 2)
            self.assertGreaterEqual(to_string["binary_roundtrip_hits"], 2)
            decode = ops["TextDecoder.prototype.decode"]
            self.assertEqual(decode["large_string_outputs"], 1)
            self.assertEqual(decode["large_binary_input_calls"], 1)
            self.assertEqual(decode["binary_roundtrip_hits"], 1)
            self.assertEqual(decode["callers"]["app_js"], 1)
            encode = ops["TextEncoder.prototype.encode"]
            self.assertEqual(encode["large_input_calls"], 1)
            self.assertEqual(encode["large_binary_outputs"], 1)
            self.assertEqual(encode["string_input_reobserved"], 1)

            movement = report["byte_movement"]
            string_to_bytes = {
                (edge["producer"], edge["consumer"]): edge["count"]
                for edge in movement["string_to_byte_edges"]
            }
            self.assertGreaterEqual(
                string_to_bytes.get(("JSON.stringify", "Buffer.from"), 0), 1
            )
            self.assertGreaterEqual(
                string_to_bytes.get(("String.prototype.slice", "Buffer.from"), 0),
                1,
            )
            self.assertGreaterEqual(
                string_to_bytes.get(
                    ("JSON.stringify", "TextEncoder.prototype.encode"), 0
                ),
                1,
            )
            string_to_string = {
                (edge["producer"], edge["consumer"]): edge["count"]
                for edge in movement["string_to_string_edges"]
            }
            self.assertGreaterEqual(
                string_to_string.get(("JSON.stringify", "JSON.parse"), 0), 1
            )
            binary_edges = {
                (edge["producer"], edge["consumer"]): edge["count"]
                for edge in movement["binary_roundtrip_edges"]
            }
            self.assertGreaterEqual(
                binary_edges.get(
                    ("Buffer.from", "Buffer.prototype.toString"), 0
                ),
                1,
            )
            self.assertGreaterEqual(
                binary_edges.get(
                    ("Buffer.from", "TextDecoder.prototype.decode"), 0
                ),
                1,
            )

            groups = report["repeat_digest_groups"]
            self.assertGreaterEqual(len(groups), 2)
            self.assertTrue(
                all(
                    isinstance(group["digest"], str)
                    and len(group["digest"]) == 64
                    and re.fullmatch(r"[0-9a-f]{64}", group["digest"])
                    for group in groups
                )
            )
            self.assertGreaterEqual(report["repeat_digest_groups_total"], 2)

    def test_child_gate_and_inert_mode(self):
        with tempfile.TemporaryDirectory(
            prefix="j12-fixture-", dir="/tmp/opencode"
        ) as tmp_str:
            tmp = Path(tmp_str)
            baseline = self.run_fixture(tmp, False, False)[0]
        with tempfile.TemporaryDirectory(
            prefix="j12-fixture-", dir="/tmp/opencode"
        ) as tmp_str:
            tmp = Path(tmp_str)
            # Boundaries flag set, but neither COPILOT_RUN_APP nor the test
            # override is present: preload must stay inert and write nothing.
            package = tmp / "pkg"
            package.mkdir()
            (package / "app.js").write_text(FIXTURE_APP, encoding="utf-8")
            (package / "dep.js").write_text(FIXTURE_DEP, encoding="utf-8")
            home = tmp / "home"
            home.mkdir()
            out = tmp / "pre.out"
            env = {
                "HOME": str(home),
                "TMPDIR": str(tmp),
                "PATH": "/usr/bin:/bin",
                "LANG": "C.UTF-8",
                "TERM": "xterm-256color",
                "OZMA_J12_BOUNDARIES": "1",
                "OZMA_J12_PACKAGE_ROOT": str(package),
                "OZMA_J12_OUT": str(out),
            }
            proc = subprocess.run(
                [
                    str(ENGINE),
                    "--require",
                    str(PRELOAD),
                    str(package / "app.js"),
                ],
                env=env,
                cwd=str(package),
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout, baseline.stdout)
            self.assertFalse(out.exists())


class NetworkAndIntegrationTests(unittest.TestCase):
    def test_net_check_only(self):
        proc = subprocess.run(
            [
                sys.executable,
                str(ROOT / "run_boundaries.py"),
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
        self.assertFalse(policy["credentials_in_child_env"])
        self.assertFalse(policy["ambient_env_forwarded"])

    def test_short_attribution_run(self):
        policy = base.enforce_network_policy()
        before, count_before = base.tree_digest(PACKAGE)
        result_holder = {}

        with tempfile.TemporaryDirectory(
            prefix="j12-integration-", dir="/tmp/opencode"
        ) as tmp_str:
            tmp = Path(tmp_str)
            output = tmp / "integration.json"
            report = rb.run_mode(
                "attribution",
                1,
                1000,
                0.02,
                120.0,
                1,
                output,
                ENGINE.resolve(strict=True),
                PACKAGE.resolve(strict=True),
                policy,
                sha256_file(PRELOAD),
                PRELOAD,
            )
            result_holder["report"] = report
            result_holder["output_exists"] = output.is_file()
            self.assertTrue(output.is_file())
            report_text = output.read_text(encoding="utf-8")
            assert_sanitized(self, report_text)
            parsed = json.loads(report_text)
            self.assertTrue(parsed["run"]["completed"])
            self.assertEqual(parsed["run"]["turns_completed"], 1)
            self.assertEqual(parsed["run"]["close"]["method"], "/exit")
            self.assertTrue(parsed["run"]["close"]["clean"])
            self.assertTrue(parsed["run"]["workspace"]["disposable_cleaned"])
            self.assertFalse(
                parsed["run"]["workspace"]["trusted_folder_persisted"]
            )
            self.assertTrue(parsed["run"]["workspace"]["workdir_unchanged"])
            pre = parsed["preload"]["report"]
            self.assertIsNotNone(pre)
            self.assertTrue(pre["app_child_detected"])
            self.assertEqual(pre["ops_failed"], [])
            self.assertGreater(pre["totals"]["large_string_outputs"], 0)
            self.assertGreater(pre["totals"]["app_js_large_outputs"], 0)
            self.assertGreater(
                pre["operations"]["String.prototype.substring"][
                    "large_string_outputs"
                ],
                0,
            )
            self.assertEqual(
                pre["operations"]["String.prototype.substring"]["callers"][
                    "app_js"
                ],
                pre["operations"]["String.prototype.substring"][
                    "large_string_outputs"
                ],
            )
        after, count_after = base.tree_digest(PACKAGE)
        self.assertEqual(before, after)
        self.assertEqual(count_before, count_after)
        self.assertTrue(result_holder["output_exists"])


class StoredResultsTests(unittest.TestCase):
    def load(self, name: str) -> tuple[dict, str]:
        path = RESULTS / name
        self.assertTrue(path.is_file(), f"missing {path}")
        text = path.read_text(encoding="utf-8")
        return json.loads(text), text

    def common_checks(self, report: dict, text: str) -> None:
        assert_sanitized(self, text)
        self.assertEqual(report["package"]["version"], "1.0.63")
        self.assertEqual(report["package"]["commit"], "c440c72e8c")
        self.assertEqual(
            report["package"]["loader_sha256"], EXPECTED_HASHES["npm-loader.js"]
        )
        self.assertEqual(
            report["package"]["index_sha256"], EXPECTED_HASHES["index.js"]
        )
        self.assertEqual(report["package"]["app_sha256"], EXPECTED_HASHES["app.js"])
        self.assertTrue(report["package"]["unchanged"])
        self.assertEqual(
            report["package"]["tree_sha256_before"],
            report["package"]["tree_sha256_after"],
        )
        self.assertEqual(report["package"]["file_count"], 316)
        self.assertTrue(report["inputs_unchanged"])
        self.assertEqual(report["engine"]["runtime_version"], "v24.22.1")
        run = report["run"]
        self.assertEqual(run["turns_requested"], 20)
        self.assertEqual(run["turns_completed"], 20)
        self.assertEqual(run["lines_per_response"], 1000)
        self.assertEqual(len(run["rows"]), 20)
        self.assertEqual(run["missing_markers"], [])
        self.assertTrue(run["completed"])
        self.assertFalse(run["timed_out"])
        self.assertIsNone(run["failure"])
        counts = run["counts"]
        self.assertEqual(counts["provider_request_count"], 20)
        self.assertEqual(counts["server_response_count"], 20)
        self.assertEqual(counts["extra_provider_request_count"], 0)
        self.assertEqual(counts["matched_completion_response_count"], 20)
        self.assertTrue(counts["request_count_ok"])
        self.assertTrue(counts["response_count_ok"])
        self.assertTrue(counts["output_marker_count_ok"])
        close = run["close"]
        self.assertEqual(close["method"], "/exit")
        self.assertTrue(close["clean"])
        self.assertTrue(close["eof_seen"])
        self.assertEqual(close["exit_status"], 0)
        self.assertIsNone(close["signal"])
        workspace = run["workspace"]
        self.assertTrue(workspace["empty_at_start"])
        self.assertTrue(workspace["session_only_folder_confirmation"])
        self.assertTrue(workspace["workdir_unchanged"])
        self.assertFalse(workspace["trusted_folder_persisted"])
        self.assertTrue(workspace["disposable_cleaned"])
        self.assertEqual(
            run["credentials"],
            {
                "github_token_env": False,
                "provider_api_key_env": False,
                "provider_bearer_token_env": False,
            },
        )
        self.assertEqual(run["tool_grants"], [])
        network = run["network"]
        self.assertEqual(network["interfaces"], ["lo"])
        self.assertFalse(network["default_route_present"])
        self.assertEqual(network["loopback_connect"], "allowed")
        self.assertEqual(network["external_connect"], "denied")
        self.assertEqual(network["external_probe_errno"], "ENETUNREACH")
        self.assertFalse(network["credentials_in_child_env"])
        self.assertFalse(network["ambient_env_forwarded"])
        self.assertEqual(
            report["preload"]["file_sha256"], sha256_file(PRELOAD)
        )
        self.assertEqual(report["preload"]["report_sanitization_errors"], [])
        self.assertTrue(report["completion_checks"]["ok"])
        self.assertEqual(report["completion_checks"]["errors"], [])
        # Synthetic turn markers are retained only as row labels for marker
        # checks; response text/arguments are absent.
        self.assertNotIn("const record_", text)
        self.assertNotIn("J12SECRET", text)

    def test_attribution_results(self):
        report, text = self.load("boundaries_attribution.json")
        self.common_checks(report, text)
        self.assertEqual(report["mode"], "attribution")
        self.assertEqual(report["status"], "finished")
        self.assertTrue(report["preload"]["enabled"])
        self.assertTrue(report["preload"]["caller_attribution_requested"])
        self.assertIn(
            "not used for timing", report["run"]["elapsed_note"]
        )
        pre = report["preload"]["report"]
        self.assertIsNotNone(pre)
        self.assertTrue(pre["app_child_detected"])
        self.assertTrue(pre["caller_attribution_enabled"])
        self.assertTrue(pre["caller_attribution_available"])
        self.assertEqual(pre["ops_failed"], [])
        self.assertEqual(len(pre["ops_wrapped"]), 11)
        self.assertFalse(pre["content_retained"])
        self.assertFalse(pre["arguments_retained"])
        self.assertFalse(pre["env_or_paths_retained"])
        self.assertEqual(pre["threshold_utf16_code_units"], 16384)
        self.assertEqual(pre["digest_table"]["overflow_events"], 0)
        self.assertLessEqual(
            pre["digest_table"]["entries"],
            pre["limits"]["max_digest_entries"],
        )
        self.assertLessEqual(
            len(pre["repeat_digest_groups"]),
            pre["limits"]["max_repeat_groups"],
        )
        self.assertGreaterEqual(pre["repeat_digest_groups_total"], 1)
        for group in pre["repeat_digest_groups"]:
            self.assertRegex(group["digest"], r"^[0-9a-f]{64}$")

        totals = pre["totals"]
        self.assertGreater(totals["large_string_outputs"], 1000)
        self.assertEqual(
            totals["app_js_large_outputs"]
            + totals["runtime_large_outputs"]
            + totals["dependencies_large_outputs"]
            + totals["other_large_outputs"]
            + totals["unknown_large_outputs"]
            + totals["not_collected_large_outputs"],
            totals["large_string_outputs"],
        )
        self.assertGreater(totals["app_js_large_outputs"], 1000)
        self.assertGreaterEqual(totals["runtime_large_outputs"], 1)
        self.assertEqual(totals["dependencies_large_outputs"], 0)
        self.assertEqual(totals["other_large_outputs"], 0)
        self.assertEqual(totals["unknown_large_outputs"], 0)
        self.assertEqual(totals["not_collected_large_outputs"], 0)
        self.assertGreater(totals["generated_code_marker_outputs"], 0)
        self.assertGreater(totals["end_marker_outputs"], 0)
        self.assertGreater(totals["prompt_marker_outputs"], 0)
        self.assertGreater(totals["repeat_digest_outputs"], 0)
        self.assertGreater(totals["output_reused_as_input"], 0)
        self.assertGreater(totals["large_binary_outputs"], 0)
        self.assertGreater(totals["large_binary_input_calls"], 0)

        ops = pre["operations"]
        chosen = ops["String.prototype.substring"]
        self.assertGreaterEqual(chosen["large_string_outputs"], 100)
        self.assertEqual(
            chosen["callers"]["app_js"], chosen["large_string_outputs"]
        )
        for key in (
            "runtime",
            "dependencies",
            "other",
            "unknown",
            "not_collected",
        ):
            self.assertEqual(chosen["callers"][key], 0)
        self.assertEqual(
            chosen["large_outputs_primitive_string_this"],
            chosen["large_string_outputs"],
        )
        self.assertEqual(
            chosen["large_outputs_args_undefined_or_integer"],
            chosen["large_string_outputs"],
        )
        self.assertEqual(chosen["repeat_digest_outputs"], 0)
        self.assertEqual(chosen["output_reused_as_input"], 0)
        self.assertEqual(chosen["markers"]["generated_code"], 0)
        self.assertEqual(chosen["markers"]["end_marker"], 0)
        self.assertEqual(chosen["retention_potential"], "low")
        self.assertGreater(chosen["large_input_calls"], 100000)

        stringify = ops["JSON.stringify"]
        self.assertGreater(
            stringify["large_string_outputs"], chosen["large_string_outputs"]
        )
        self.assertEqual(
            stringify["callers"]["app_js"], stringify["large_string_outputs"]
        )
        self.assertGreater(stringify["markers"]["generated_code"], 0)
        self.assertGreater(stringify["markers"]["end_marker"], 0)
        self.assertGreater(stringify["markers"]["fence"], 0)
        self.assertGreater(stringify["markers"]["prompt_marker"], 0)
        self.assertGreater(stringify["repeat_digest_outputs"], 0)
        self.assertGreater(stringify["output_reused_as_input"], 0)
        self.assertEqual(stringify["retention_potential"], "high")

        joined = ops["Array.prototype.join"]
        self.assertGreater(joined["large_string_outputs"], 0)
        self.assertEqual(
            joined["callers"]["app_js"], joined["large_string_outputs"]
        )
        self.assertGreater(joined["markers"]["generated_code"], 0)
        self.assertEqual(joined["retention_potential"], "high")

        slice_op = ops["String.prototype.slice"]
        self.assertGreater(slice_op["large_string_outputs"], 0)
        self.assertGreater(slice_op["callers"]["app_js"], 0)
        self.assertEqual(
            slice_op["large_outputs_primitive_string_this"],
            slice_op["large_string_outputs"],
        )
        self.assertEqual(
            slice_op["large_outputs_args_undefined_or_integer"],
            slice_op["large_string_outputs"],
        )
        self.assertGreater(slice_op["markers"]["generated_code"], 0)
        self.assertEqual(slice_op["retention_potential"], "high")

        self.assertEqual(ops["Buffer.prototype.toString"]["large_string_outputs"], 0)
        self.assertEqual(ops["String.prototype.split"]["large_string_outputs"], 0)
        self.assertEqual(ops["String.prototype.split"]["large_output_elements"], 0)
        self.assertEqual(ops["JSON.parse"]["large_string_outputs"], 0)
        self.assertGreater(ops["JSON.parse"]["large_input_calls"], 0)
        self.assertGreater(ops["JSON.parse"]["string_input_reobserved"], 0)
        decode = ops["TextDecoder.prototype.decode"]
        self.assertGreaterEqual(decode["large_string_outputs"], 1)
        self.assertEqual(decode["callers"]["app_js"], 0)
        self.assertGreaterEqual(decode["callers"]["runtime"], 1)
        self.assertGreaterEqual(decode["large_binary_input_calls"], 1)
        self.assertGreater(
            ops["Buffer.from"]["large_binary_outputs"], 0
        )
        self.assertGreater(
            ops["TextEncoder.prototype.encode"]["large_binary_outputs"], 0
        )

        movement = pre["byte_movement"]
        string_to_byte = {
            (e["producer"], e["consumer"]): e["count"]
            for e in movement["string_to_byte_edges"]
        }
        self.assertGreaterEqual(
            string_to_byte.get(("String.prototype.slice", "Buffer.from"), 0), 1
        )
        self.assertGreaterEqual(
            string_to_byte.get(
                ("String.prototype.slice", "TextEncoder.prototype.encode"), 0
            ),
            1,
        )
        string_to_string = {
            (e["producer"], e["consumer"]): e["count"]
            for e in movement["string_to_string_edges"]
        }
        self.assertGreaterEqual(
            string_to_string.get(("JSON.stringify", "JSON.parse"), 0), 1
        )
        self.assertEqual(movement["counts"]["binary_roundtrip_hits"], 0)

    def test_timing_results_separate(self):
        report, text = self.load("boundaries_timing.json")
        self.common_checks(report, text)
        self.assertEqual(report["mode"], "timing")
        self.assertEqual(report["status"], "finished")
        self.assertFalse(report["preload"]["enabled"])
        self.assertIsNone(report["preload"]["report"])
        self.assertFalse(report["preload"]["caller_attribution_requested"])
        self.assertIn("timing-only", report["run"]["elapsed_note"])
        self.assertGreater(report["run"]["elapsed_s"], 0)
        self.assertNotIn("String.prototype.substring", text)

    def test_pinned_upstream_and_preload_hashes(self):
        upstream = (ROOT / "../../session/newer/pty_engine24.py").resolve(
            strict=True
        )
        self.assertEqual(sha256_file(upstream), REUSED_PTY_ENGINE24_SHA256)
        self.assertTrue(PRELOAD.is_file())
        self.assertTrue((ROOT / "run_boundaries.py").is_file())


if __name__ == "__main__":
    ensure_netns()
    sys.argv = [arg for arg in sys.argv if arg != "--in-netns"]
    unittest.main(verbosity=2)
