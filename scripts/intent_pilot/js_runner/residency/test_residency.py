#!/usr/bin/env python3
"""Tests for the J7-J9 synthetic residency experiment and recorded evidence."""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from generate_dataset import (
    LINES_PER_TURN,
    TURNS,
    create_dataset,
    generate_turn,
)

ROOT = Path(__file__).resolve().parent
JS_RUNNER = ROOT.parent
HOST = JS_RUNNER / "host" / "target" / "release" / "ozma-js"
SESSION_STORE = (
    JS_RUNNER.parent / "claude_bench" / "acquire" / "session_store"
)
ADDON = SESSION_STORE / "session_store.node"
NODE22 = Path(
    "/tmp/opencode/ozma-js-feasibility/node_modules/node-linux-x64/bin/node"
)
BUN = Path(
    "/tmp/opencode/ozma-bun/node_modules/@oven/bun-linux-x64/bin/bun"
)
EXPECTED_INPUT_SHA256 = (
    "1607768d077f50259dece87fd6fd7a9cf81ee5967e3ba69f0e4fe5706aa6784c"
)
EXPECTED_TRANSCRIPT_SHA256 = (
    "cd8f8d775edab8c65f8d90404924a4297c9b098eb9de4dba8f66046f80e5f72c"
)
EXPECTED_VIEWPORT_DIGEST = (
    "f8754792df9da94936aaf57861c57b1f6e9c6ecb201834aa80dbcc705723386a"
)
EXPECTED_SINGLE_PASS_VIEWPORT_DIGEST = (
    "7db6278174a3c8d6fa2e89bacc575cd96301d88bf78c1222a1a729acca58141a"
)


def run_worker(binary, flags, mode, input_path, transcript, cwd):
    env = {
        "HOME": str(cwd),
        "TMPDIR": str(cwd),
        "PATH": "/usr/bin:/bin",
        "LANG": "C.UTF-8",
        "TZ": "UTC",
    }
    command = [
        str(binary),
        *flags,
        str(ROOT / "scroll.cjs"),
        "--mode",
        mode,
        "--input",
        str(input_path),
        "--transcript",
        str(transcript),
        "--addon",
        str(ADDON),
        "--viewport-size",
        "12",
        "--viewports",
        "12",
        "--passes",
        "1",
        "--idle-ms",
        "20",
    ]
    completed = subprocess.run(
        command,
        env=env,
        cwd=str(cwd),
        capture_output=True,
        text=True,
        timeout=30,
    )
    if completed.returncode != 0:
        raise AssertionError(
            f"worker failed: {command}\n{completed.stdout}\n{completed.stderr}"
        )
    results = []
    for line in completed.stdout.splitlines():
        line = line.strip()
        if line.startswith("{"):
            value = json.loads(line)
            if value.get("event") == "result":
                results.append(value)
    if len(results) != 1:
        raise AssertionError(f"expected one result line, got {len(results)}")
    return results[0]


class ResidencyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        base = Path("/tmp/opencode")
        if not base.is_dir():
            base = Path(tempfile.gettempdir())
        cls.temp = Path(tempfile.mkdtemp(prefix="ozma-residency-test-", dir=str(base)))
        cls.dataset = create_dataset(SESSION_STORE, cls.temp / "data")
        cls.input = cls.temp / "data" / "turns.jsonl"
        cls.transcript = cls.temp / "data" / "turns.transcript"

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.temp, ignore_errors=True)

    def test_dataset_is_650_turns_of_1000_line_code(self):
        self.assertEqual(TURNS, 650)
        self.assertEqual(LINES_PER_TURN, 1000)
        self.assertEqual(self.dataset["records"], 650)
        self.assertEqual(self.dataset["input_sha256"], EXPECTED_INPUT_SHA256)
        self.assertEqual(
            self.dataset["transcript_sha256"], EXPECTED_TRANSCRIPT_SHA256
        )
        self.assertEqual(self.dataset["generation"], 651)
        self.assertEqual(self.dataset["integrity"], "ok")
        with self.input.open("r", encoding="utf-8") as stream:
            records = [json.loads(line) for line in stream if line.strip()]
        self.assertEqual(len(records), 650)
        for turn, record in enumerate(records):
            text = record["text"]
            self.assertEqual(text.count("\n"), 1000)
            lines = text.splitlines()
            self.assertEqual(len(lines), 1000)
            self.assertTrue(
                lines[0].startswith(
                    f"// turn {turn:04d} synthetic 1000-line code unit line 0000"
                )
            )
            self.assertEqual(lines[-1], f"}} // end unit_{turn:04d}_0999")
        # Regenerating one turn is deterministic and independent of source paths.
        self.assertEqual(generate_turn(17), generate_turn(17))

    def test_session_store_addon_api_unmodified_surface(self):
        script = (
            "const a=require(process.argv[1]);"
            "console.log(JSON.stringify(Object.getOwnPropertyNames(a).sort()))"
        )
        completed = subprocess.run(
            [str(HOST), "-e", script, str(ADDON)],
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        names = json.loads(completed.stdout)
        self.assertEqual(
            names,
            ["append", "close", "count", "meta", "open", "read", "stats"],
        )

    def test_host_and_control_v8_flag_support(self):
        host_options = subprocess.run(
            [str(HOST), "--v8-options"],
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(host_options.returncode, 0)
        self.assertIn("--optimize-for-size", host_options.stdout)
        probe = (
            "console.log(JSON.stringify({v:process.version,"
            "execArgv:process.execArgv}))"
        )
        host_probe = subprocess.run(
            [str(HOST), "--optimize-for-size", "-e", probe],
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(host_probe.returncode, 0, host_probe.stderr)
        host_info = json.loads(host_probe.stdout)
        self.assertEqual(host_info["v"], "v22.22.3")
        self.assertIn("--optimize-for-size", host_info["execArgv"])
        if NODE22.is_file():
            node_probe = subprocess.run(
                [str(NODE22), "--optimize-for-size", "-e", probe],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(node_probe.returncode, 0, node_probe.stderr)
            self.assertIn(
                "--optimize-for-size",
                json.loads(node_probe.stdout)["execArgv"],
            )
        if BUN.is_file():
            bun_probe = subprocess.run(
                [str(BUN), "-e", "console.log(process.versions.bun)"],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(bun_probe.returncode, 0, bun_probe.stderr)
            self.assertTrue(bun_probe.stdout.strip())

    def test_eager_lazy_and_control_parity_and_bounds(self):
        work = self.temp / "workers"
        work.mkdir(exist_ok=True)
        configurations = [
            ("ozma-js default eager", HOST, [], "eager"),
            ("ozma-js default lazy", HOST, [], "lazy"),
            (
                "ozma-js optimize eager",
                HOST,
                ["--optimize-for-size"],
                "eager",
            ),
            (
                "ozma-js optimize lazy",
                HOST,
                ["--optimize-for-size"],
                "lazy",
            ),
        ]
        if NODE22.is_file():
            configurations.extend(
                [
                    ("Node 22 default eager", NODE22, [], "eager"),
                    ("Node 22 default lazy", NODE22, [], "lazy"),
                    (
                        "Node 22 optimize lazy",
                        NODE22,
                        ["--optimize-for-size"],
                        "lazy",
                    ),
                ]
            )
        if BUN.is_file():
            configurations.extend(
                [
                    ("Bun default eager", BUN, [], "eager"),
                    ("Bun default lazy", BUN, [], "lazy"),
                ]
            )
        results = []
        for label, binary, flags, mode in configurations:
            with self.subTest(label=label):
                result = run_worker(
                    binary, flags, mode, self.input, self.transcript, work
                )
                self.assertEqual(
                    result["scroll"]["overall_viewport_digest"],
                    EXPECTED_SINGLE_PASS_VIEWPORT_DIGEST,
                )
                self.assertTrue(result["checks"]["record_count_650"])
                self.assertTrue(result["checks"]["retained_viewport_bounded"])
                self.assertTrue(result["scroll"]["checks"]["all_messages_1000_lines"])
                self.assertTrue(result["scroll"]["checks"]["all_markers_matched"])
                self.assertTrue(
                    result["scroll"]["checks"][
                        "per_viewport_bytes_below_full_payload"
                    ]
                )
                if mode == "lazy":
                    self.assertEqual(result["scroll"]["addon_read_calls"], 144)
                    self.assertEqual(result["scroll"]["messages_materialized"], 144)
                    self.assertEqual(result["stats"]["records"], 650)
                    self.assertEqual(result["stats"]["integrity"], "ok")
                else:
                    self.assertEqual(result["scroll"]["addon_read_calls"], 0)
                results.append(result)
        digest = results[0]["scroll"]["overall_viewport_digest"]
        viewport_digests = [
            record["digest"]
            for record in results[0]["scroll"]["viewport_records"]
        ]
        for result in results[1:]:
            self.assertEqual(result["scroll"]["overall_viewport_digest"], digest)
            self.assertEqual(
                [record["digest"] for record in result["scroll"]["viewport_records"]],
                viewport_digests,
            )
        lazy = next(
            result for result in results if result["mode"] == "lazy"
        )
        self.assertEqual(lazy["scroll"]["bytes_materialized_scroll"], 649500 * 12)
        self.assertEqual(lazy["scroll"]["max_viewport_bytes"], 649500)
        self.assertEqual(lazy["retained_viewport_bytes"], 649500)
        self.assertLess(
            lazy["scroll"]["max_viewport_bytes"],
            self.dataset["payload_bytes"] / 40,
        )

    def test_recorded_evidence(self):
        memory_path = ROOT / "results" / "memory.json"
        startup_path = ROOT / "results" / "copilot_startup.json"
        self.assertTrue(memory_path.is_file(), "results/memory.json missing")
        self.assertTrue(startup_path.is_file(), "results/copilot_startup.json missing")
        memory = json.loads(memory_path.read_text(encoding="utf-8"))
        startup = json.loads(startup_path.read_text(encoding="utf-8"))
        self.assertEqual(memory["schema"], "ozma.js_runner.residency.memory/1")
        self.assertTrue(memory["parity"]["all_runs_match"])
        self.assertEqual(
            memory["parity"]["overall_viewport_digest"], EXPECTED_VIEWPORT_DIGEST
        )
        self.assertEqual(memory["dataset"]["turns"], 650)
        self.assertEqual(memory["dataset"]["lines_per_turn"], 1000)
        self.assertEqual(
            memory["dataset"]["transcript_sha256"], EXPECTED_TRANSCRIPT_SHA256
        )
        self.assertTrue(memory["artifacts"]["session_store_addon_unchanged"])
        self.assertEqual(len(memory["summary"]), 10)
        self.assertEqual(len(memory["runs"]), 20)
        for row in memory["summary"]:
            self.assertEqual(row["overall_viewport_digest"], EXPECTED_VIEWPORT_DIGEST)
            if row["mode"] == "lazy":
                self.assertEqual(row["addon_read_calls"], 288)
                self.assertLess(row["max_viewport_bytes"], 1000000)
            else:
                self.assertEqual(row["addon_read_calls"], 0)

        self.assertEqual(
            startup["schema"], "ozma.js_runner.residency.copilot_startup/1"
        )
        self.assertTrue(startup["flag_support"]["supported"])
        self.assertTrue(startup["checks"]["all_checks_passed"])
        self.assertTrue(startup["parity"]["all_stdout_identical"])
        self.assertTrue(startup["parity"]["all_exit_zero"])
        self.assertTrue(startup["parity"]["stderr_all_empty"])
        self.assertTrue(startup["parity"]["entry_unchanged"])
        self.assertEqual(startup["design"]["pair_count"], 3)
        self.assertEqual(startup["design"]["runs"], 6)
        self.assertEqual(len(startup["pairs"]), 3)
        self.assertEqual(
            [pair["order"] for pair in startup["pairs"]], ["AB", "BA", "AB"]
        )
        for run in startup["runs"]:
            self.assertEqual(run["exit_code"], 0)
            self.assertGreater(run["memory_kb"]["peak_pss_kb"], 0)
            self.assertGreater(run["memory_kb"]["peak_rss_kb"], 0)
        deltas = startup["paired_deltas"]["peak_rss_kb_B_minus_A"]
        self.assertEqual(len(deltas), 3)
        self.assertTrue(all(delta < 0 for delta in deltas))

    def test_recorded_pty_evidence(self):
        pty_path = ROOT / "results" / "copilot_pty.json"
        self.assertTrue(pty_path.is_file(), "results/copilot_pty.json missing")
        report = json.loads(pty_path.read_text(encoding="utf-8"))
        self.assertEqual(report["schema"], "ozma.js_runner.residency.copilot_pty/1")
        self.assertEqual(report["design"]["pair_count"], 6)
        self.assertEqual(report["design"]["trials"], 12)
        self.assertEqual(
            report["design"]["pair_orders"],
            ["AB", "BA", "AB", "BA", "AB", "BA"],
        )
        self.assertTrue(report["checks"]["all_checks_passed"])
        self.assertTrue(report["flag_support"]["supported"])
        self.assertTrue(report["checks"]["entry_unchanged"])
        self.assertEqual(
            report["artifacts"]["entry_sha256_before"],
            "8d92a3f72ae19ed0cc0b18cd4e37bac0f4bf198f78fe9532f52482c4d7f482cf",
        )
        self.assertEqual(
            report["artifacts"]["entry_sha256_before"],
            report["artifacts"]["entry_sha256_after"],
        )
        self.assertEqual(len(report["pairs"]), 6)
        self.assertEqual(len(report["trials"]), 12)
        self.assertEqual(
            [pair["order"] for pair in report["pairs"]],
            ["AB", "BA", "AB", "BA", "AB", "BA"],
        )
        for condition in ("A", "B"):
            self.assertEqual(report["summary"][condition]["trials"], 6)
        for trial in report["trials"]:
            self.assertTrue(trial["confirmation"])
            self.assertFalse(trial["accepted_trust"])
            self.assertFalse(trial["login_attempted"])
            self.assertEqual(trial["keys_sent"], ["C-c", "C-c"])
            self.assertTrue(trial["resize_redrew_prompt"])
            self.assertEqual(trial["interrupts_to_exit"], 2)
            self.assertEqual(trial["exit_status"], 0)
            self.assertIsNone(trial["signal"])
            self.assertTrue(trial["clean_exit"])
            self.assertEqual(trial["root_environ_has_credentials"], [])
            self.assertTrue(trial["root_environ_home_matches_isolated_home"])
            self.assertTrue(trial["fresh_home_empty_before"])
            self.assertEqual(trial["credential_keys_in_spawn_env"], [])
            confirm = trial["at_confirmation"]
            settled = trial["settled_after_2s"]
            self.assertEqual(confirm["process_count"], 1)
            self.assertEqual(settled["process_count"], 1)
            self.assertEqual(confirm["rss_kb"], settled["rss_kb"])
            self.assertEqual(confirm["pss_anon_kb"], settled["pss_anon_kb"])
            self.assertGreater(trial["confirmation_latency_ms"], 0)
        for metric in (
            "confirmation_pss_kb",
            "settled_pss_kb",
            "confirmation_rss_kb",
            "settled_rss_kb",
            "confirmation_pss_anon_kb",
            "settled_pss_anon_kb",
        ):
            delta = report["paired_deltas_B_minus_A"][metric]
            self.assertEqual(delta["count"], 6)
            self.assertLess(delta["median"], 0)
        latency_delta = report["paired_deltas_B_minus_A"]["confirmation_latency_ms"]
        self.assertEqual(latency_delta["count"], 6)
        self.assertGreater(latency_delta["median"], 0)

    def test_host_artifact_digest_matches_evidence(self):
        memory = json.loads(
            (ROOT / "results" / "memory.json").read_text(encoding="utf-8")
        )
        import hashlib

        def digest(path):
            hash_object = hashlib.sha256()
            with path.open("rb") as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    hash_object.update(chunk)
            return hash_object.hexdigest()

        self.assertEqual(memory["artifacts"]["host_sha256"], digest(HOST))
        self.assertEqual(
            memory["artifacts"]["session_store_addon_sha256"], digest(ADDON)
        )
        for name in ("copilot_startup.json", "copilot_pty.json"):
            record = json.loads(
                (ROOT / "results" / name).read_text(encoding="utf-8")
            )
            self.assertEqual(record["artifacts"]["host_sha256"], digest(HOST))


if __name__ == "__main__":
    unittest.main(verbosity=2)
