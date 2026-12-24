#!/usr/bin/env python3
"""Integration tests for the opt-in memory-saver governor.

Covers real V8 toggling/restore, duty/cooldown counters, exit cleanup, worker
isolation, unsupported-engine fallback and actual loader/app child coverage.
All generated state stays in temporary directories under /tmp/opencode.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent
PRELOAD = HERE / "preload.cjs"
ADDON = HERE / "build" / "ozma_governor.node"
ENGINE24 = Path("/tmp/opencode/ozma-engine24/cargo-target/release/ozma-js")
OLD_ENGINE22 = Path("/tmp/opencode/ozma-rc1/build/ozma-js")
NODE20 = Path("/usr/bin/node")
PTY_ENGINE24 = HERE.parent.parent / "session" / "newer" / "pty_engine24.py"


def clean_env(extra: dict[str, str]) -> dict[str, str]:
    env = {
        "HOME": "/tmp/opencode",
        "TMPDIR": "/tmp/opencode",
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
    }
    env.update(extra)
    return env


def numeric_only(value: object) -> bool:
    if not isinstance(value, dict):
        return False
    return all(
        isinstance(item, (int, float)) and not isinstance(item, bool)
        for item in value.values()
    )


class GovernorTests(unittest.TestCase):
    def setUp(self) -> None:
        if not ADDON.is_file():
            self.fail(f"addon not built: {ADDON}")
        if not ENGINE24.is_file():
            self.fail(f"engine24 missing: {ENGINE24}")
        self.root = Path(tempfile.mkdtemp(prefix="gov-test-", dir="/tmp/opencode"))

    def tearDown(self) -> None:
        shutil.rmtree(self.root, ignore_errors=True)

    def run_node(
        self,
        engine: Path,
        script: str,
        env: dict[str, str],
        timeout: float = 20.0,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(engine), "--require", str(PRELOAD), "-e", script],
            env=clean_env(env),
            cwd=str(self.root),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout,
        )

    def test_toggle_disable_restores_default_and_numeric_stats(self) -> None:
        stats_file = self.root / "toggle.json"
        script = f"""
const preload = require({json.dumps(str(PRELOAD))});
const keep = [];
for (let i = 0; i < 40; i++) keep.push(Buffer.alloc(1024 * 1024, 1));
const deadline = Date.now() + 3000;
const probe = setInterval(() => {{
  const s = preload.stats();
  if (s.mode === 1 && s.high_triggers >= 1) {{
    clearInterval(probe);
    const restored = preload.disable();
    const after = preload.stats();
    console.log(JSON.stringify({{restored, before: s, after}}));
    process.exit(0);
  }}
  if (Date.now() > deadline) {{
    clearInterval(probe);
    console.log(JSON.stringify({{timeout: true, stats: s}}));
    process.exit(2);
  }}
}}, 20);
"""
        proc = self.run_node(
            ENGINE24,
            script,
            {
                "OZMA_GOVERNOR_STATS_FILE": str(stats_file),
                "OZMA_GOVERNOR_HIGH_MIB": "1",
                "OZMA_GOVERNOR_LOW_MIB": "0",
                "OZMA_GOVERNOR_INTERVAL_MS": "20",
                "OZMA_GOVERNOR_MAX_DUTY_MS": "5000",
                "OZMA_GOVERNOR_COOLDOWN_MS": "1000",
            },
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        payload = json.loads(proc.stdout.strip())
        self.assertNotIn("timeout", payload)
        self.assertEqual(payload["restored"], 1)
        self.assertEqual(payload["before"]["mode"], 1)
        self.assertGreaterEqual(payload["before"]["apply_on_ok"], 1)
        self.assertEqual(payload["before"]["timer_unref"], 1)
        self.assertEqual(payload["after"]["mode"], 0)
        self.assertEqual(payload["after"]["state"], 0)
        self.assertEqual(payload["after"]["enabled"], 0)
        self.assertEqual(payload["after"]["manual_restores"], 1)
        self.assertGreaterEqual(payload["after"]["apply_off_ok"], 1)
        self.assertEqual(payload["after"]["apply_failures"], 0)
        self.assertTrue(numeric_only(payload["before"]))
        self.assertTrue(numeric_only(payload["after"]))
        saved = json.loads(stats_file.read_text(encoding="utf-8"))
        self.assertTrue(numeric_only(saved))
        self.assertEqual(saved["mode"], 0)
        self.assertEqual(saved["manual_restores"], 1)
        self.assertEqual(saved["exit_restores"], 0)
        self.assertEqual(saved["addon_loaded"], 1)
        self.assertEqual(saved["sample_errors"], 0)

    def test_duty_window_restores_and_cooldown_bounds_triggers(self) -> None:
        stats_file = self.root / "duty.json"
        script = f"""
const preload = require({json.dumps(str(PRELOAD))});
const keep = [];
for (let i = 0; i < 30; i++) keep.push(Buffer.alloc(1024 * 1024, 1));
setTimeout(() => {{
  console.log(JSON.stringify(preload.stats()));
  process.exit(0);
}}, 900);
"""
        proc = self.run_node(
            ENGINE24,
            script,
            {
                "OZMA_GOVERNOR_STATS_FILE": str(stats_file),
                "OZMA_GOVERNOR_HIGH_MIB": "1",
                "OZMA_GOVERNOR_LOW_MIB": "0",
                "OZMA_GOVERNOR_INTERVAL_MS": "20",
                "OZMA_GOVERNOR_MAX_DUTY_MS": "120",
                "OZMA_GOVERNOR_COOLDOWN_MS": "180",
            },
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        saved = json.loads(stats_file.read_text(encoding="utf-8"))
        self.assertTrue(numeric_only(saved))
        self.assertGreaterEqual(saved["duty_restores"], 1)
        self.assertGreaterEqual(saved["cooldown_blocks"], 1)
        self.assertGreaterEqual(saved["cooldown_expirations"], 1)
        self.assertGreaterEqual(saved["high_triggers"], 2)
        self.assertLessEqual(saved["max_active_ms"], 400)
        self.assertEqual(saved["apply_failures"], 0)
        self.assertEqual(saved["addon_loaded"], 1)

    def test_exit_restores_default_while_active(self) -> None:
        stats_file = self.root / "exit.json"
        script = f"""
const preload = require({json.dumps(str(PRELOAD))});
const keep = [];
for (let i = 0; i < 30; i++) keep.push(Buffer.alloc(1024 * 1024, 1));
const probe = setInterval(() => {{
  const s = preload.stats();
  if (s.mode === 1) {{
    clearInterval(probe);
    process.exit(0);
  }}
}}, 20);
setTimeout(() => process.exit(3), 4000);
"""
        proc = self.run_node(
            ENGINE24,
            script,
            {
                "OZMA_GOVERNOR_STATS_FILE": str(stats_file),
                "OZMA_GOVERNOR_HIGH_MIB": "1",
                "OZMA_GOVERNOR_LOW_MIB": "0",
                "OZMA_GOVERNOR_INTERVAL_MS": "20",
                "OZMA_GOVERNOR_MAX_DUTY_MS": "5000",
                "OZMA_GOVERNOR_COOLDOWN_MS": "1000",
            },
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        saved = json.loads(stats_file.read_text(encoding="utf-8"))
        self.assertTrue(numeric_only(saved))
        self.assertEqual(saved["mode"], 0)
        self.assertEqual(saved["state"], 0)
        self.assertEqual(saved["enabled"], 0)
        self.assertEqual(saved["exit_restores"], 1)
        self.assertGreaterEqual(saved["apply_on_ok"], 1)
        self.assertGreaterEqual(saved["apply_off_ok"], 1)
        self.assertEqual(saved["apply_failures"], 0)

    def test_worker_thread_is_protected(self) -> None:
        stats_file = self.root / "worker-main.json"
        script = f"""
const {{Worker}} = require('node:worker_threads');
const preloadPath = {json.dumps(str(PRELOAD))};
const mainPreload = require(preloadPath);
const worker = new Worker(`
  const {{ parentPort }} = require('node:worker_threads');
  const p = require(${{JSON.stringify(process.env.WORKER_PRELOAD || '')}});
  parentPort.postMessage(p.stats());
`, {{ eval: true, execArgv: ['--require', preloadPath] }});
let got = null;
worker.on('message', (m) => {{
  got = m;
  console.log(JSON.stringify({{worker: m, main: mainPreload.stats()}}));
  worker.terminate().then(() => process.exit(0));
}});
worker.on('error', (e) => {{ console.error(String(e)); process.exit(7); }});
setTimeout(() => process.exit(9), 4000);
""".replace(
            "process.env.WORKER_PRELOAD || ''", json.dumps(str(PRELOAD))
        )
        proc = self.run_node(
            ENGINE24,
            script,
            {
                "OZMA_GOVERNOR_STATS_FILE": str(stats_file),
                "OZMA_GOVERNOR_HIGH_MIB": "100000",
                "OZMA_GOVERNOR_LOW_MIB": "0",
                "OZMA_GOVERNOR_INTERVAL_MS": "50",
            },
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        payload = json.loads(proc.stdout.strip())
        worker = payload["worker"]
        main = payload["main"]
        self.assertTrue(numeric_only(worker))
        self.assertTrue(numeric_only(main))
        self.assertEqual(worker["worker_thread"], 1)
        self.assertEqual(worker["main_thread"], 0)
        self.assertEqual(worker["addon_loaded"], 0)
        self.assertEqual(worker["init_status"], 0)
        self.assertEqual(main["main_thread"], 1)
        self.assertEqual(main["addon_loaded"], 1)
        self.assertEqual(main["worker_thread"], 0)
        saved = json.loads(stats_file.read_text(encoding="utf-8"))
        self.assertTrue(numeric_only(saved))
        self.assertEqual(saved["addon_loaded"], 1)
        self.assertEqual(saved["worker_thread"], 0)

    def test_unsupported_engine_falls_back_safely(self) -> None:
        engines = [path for path in (OLD_ENGINE22, NODE20) if path.is_file()]
        self.assertTrue(engines, "no older engine available for fallback test")
        for engine in engines:
            with self.subTest(engine=str(engine)):
                stats_file = self.root / f"unsupported-{engine.name}-{engine.stat().st_size}.json"
                proc = self.run_node(
                    engine,
                    'console.log("FALLBACK_OK")',
                    {"OZMA_GOVERNOR_STATS_FILE": str(stats_file)},
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertIn("FALLBACK_OK", proc.stdout)
                self.assertNotIn("Segmentation", proc.stderr)
                self.assertNotIn("Aborted", proc.stderr)
                saved = json.loads(stats_file.read_text(encoding="utf-8"))
                self.assertTrue(numeric_only(saved))
                self.assertEqual(saved["addon_loaded"], 0)
                self.assertEqual(saved["unsupported_engine"], 1)
                self.assertEqual(saved["init_error"], 0)
                self.assertEqual(saved["sample_errors"], 0)

    def test_actual_loader_child_coverage(self) -> None:
        if not PTY_ENGINE24.is_file():
            self.skipTest("read-only pty_engine24.py not present")
        stats_dir = self.root / "child-stats"
        stats_dir.mkdir()
        wrapper = self.root / "engine-wrapper.sh"
        wrapper.write_text(
            f"""#!/bin/sh
set -eu
REAL='{ENGINE24}'
PRELOAD='{PRELOAD}'
case "${{1:-}}" in
  */npm-loader.js)
    export OZMA_GOVERNOR_STATS_DIR='{stats_dir}'
    export OZMA_GOVERNOR_HIGH_MIB=1
    export OZMA_GOVERNOR_LOW_MIB=0
    export OZMA_GOVERNOR_INTERVAL_MS=20
    export OZMA_GOVERNOR_MAX_DUTY_MS=60000
    exec "$REAL" --require "$PRELOAD" "$@"
    ;;
  *)
    exec "$REAL" "$@"
    ;;
esac
""",
            encoding="utf-8",
        )
        wrapper.chmod(0o755)
        report_path = self.root / "child-report.json"
        proc = subprocess.run(
            [
                "python3",
                str(PTY_ENGINE24),
                "--arm",
                "loader_default",
                "--turns",
                "1",
                "--engine24",
                str(wrapper),
                "--output",
                str(report_path),
                "--arm-limit",
                "60",
            ],
            cwd=str(HERE),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=90,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
        report = json.loads(report_path.read_text(encoding="utf-8"))
        self.assertTrue(report["completed"])
        self.assertTrue(report["close"]["clean"])
        records = [
            json.loads(path.read_text(encoding="utf-8"))
            for path in sorted(stats_dir.glob("governor-*.json"))
        ]
        self.assertEqual(len(records), 2, records)
        for record in records:
            self.assertTrue(numeric_only(record))
            self.assertEqual(record["addon_loaded"], 1)
            self.assertEqual(record["init_status"], 1)
        by_pid = {record["pid"]: record for record in records}
        child = next(
            record
            for record in records
            if record["ppid"] in by_pid and record["ppid"] != record["pid"]
        )
        parent = by_pid[child["ppid"]]
        self.assertEqual(child["ppid"], parent["pid"])
        self.assertGreaterEqual(child["samples"], 1)
        self.assertGreaterEqual(child["high_triggers"], 1)
        self.assertGreaterEqual(parent["samples"], 1)
        self.assertEqual(child["mode"], 0)
        self.assertGreaterEqual(child["exit_restores"], 1)


if __name__ == "__main__":
    unittest.main()
