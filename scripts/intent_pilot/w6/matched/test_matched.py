#!/usr/bin/python3
"""Unit tests for the I3/E3 matched runner (no B/C collection)."""

from __future__ import annotations

import copy
import json
import os
import stat
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import runner as r  # noqa: E402


FULL_CONFIG = {
    "diagnostic": False,
    "arm_seconds": 1800.0,
    "task_interval": 30.0,
    "sample_interval": 1.0,
    "switches_per_task": 5,
    "pressure_sequence": "none",
    "pressure_at_ratio": 0.5,
    "pressure_hold_seconds": None,
    "pressure_every_seconds": None,
    "profile_seed": 1,
}


def write_executable(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class ScheduleTests(unittest.TestCase):
    def test_full_schedule_aa_then_rotating_abc(self):
        tasks = r.build_schedule()
        self.assertEqual(len(tasks), len(r.all_scenarios()) * (6 * 2 + 6 * 3))
        self.assertEqual(len({task.key for task in tasks}), len(tasks))
        by_scenario = {}
        for task in tasks:
            by_scenario.setdefault(task.scenario, []).append(task)
        self.assertEqual(len(by_scenario), 8)
        for scenario, scenario_tasks in by_scenario.items():
            self.assertEqual(scenario_tasks[0].block_kind, "aa")
            aa = [t for t in scenario_tasks if t.block_kind == "aa"]
            abc = [t for t in scenario_tasks if t.block_kind == "abc"]
            self.assertEqual(len(aa), 12)
            self.assertEqual(len(abc), 18)
            self.assertTrue(all(t.arm == "A" for t in aa))
            self.assertEqual(
                [t.block_index for t in aa],
                [i for i in range(1, 7) for _ in range(2)],
            )
            self.assertEqual(aa[-1].block_index, 6)
            seen_orders = []
            for index in range(1, 7):
                block = [t for t in abc if t.block_index == index]
                self.assertEqual(len(block), 3)
                self.assertEqual(tuple(t.arm for t in block), r.PERMUTATIONS[index - 1])
                seen_orders.append(tuple(t.arm for t in block))
            self.assertEqual(set(seen_orders), set(r.PERMUTATIONS))

    def test_filter_single_block_scenario(self):
        flt = r.ScheduleFilter(
            scenarios=("native:mixed:cold",),
            block_kinds=("abc",),
            block_indices=(3,),
        )
        tasks = r.build_schedule(flt)
        self.assertEqual(len(tasks), 3)
        self.assertTrue(all(t.scenario == "native:mixed:cold" for t in tasks))
        self.assertEqual(tuple(t.arm for t in tasks), r.PERMUTATIONS[2])
        flt_arm = r.ScheduleFilter(
            scenarios=("package/read-only/warm",),
            block_kinds=("abc",),
            block_indices=(1,),
            arms=("C",),
        )
        tasks = r.build_schedule(flt_arm)
        self.assertEqual(len(tasks), 1)
        self.assertEqual(tasks[0].arm, "C")
        self.assertEqual(tasks[0].implementation, "package")
        self.assertEqual(tasks[0].sequence, "read-only")
        self.assertEqual(tasks[0].lifecycle, "warm")

    def test_filter_validation_and_max(self):
        with self.assertRaises(ValueError):
            r.normalize_scenario("native:mixed:hot")
        with self.assertRaises(ValueError):
            r.build_schedule(r.ScheduleFilter(scenarios=("bad",)))
        tasks = r.build_schedule(r.ScheduleFilter(max_arms=4))
        self.assertEqual(len(tasks), 4)


class SanitizerTests(unittest.TestCase):
    def test_sanitizer_redacts_and_writes_valid_json(self):
        payload = {
            "token": "tok-abc",
            "Authorization": "Bearer xyz",
            "url": "http://user:pass@127.0.0.1/history?token=abc&channel=a",
            "author": "Ada",
            "nested": {
                "password": "p",
                "path": "/history?channel=a&cursor=older",
                "secret_value": "hidden",
            },
            "nan": float("nan"),
            "inf": float("inf"),
        }
        clean = r.sanitize_value(payload)
        self.assertEqual(clean["token"], "[REDACTED]")
        self.assertEqual(clean["Authorization"], "[REDACTED]")
        self.assertNotIn("tok-abc", json.dumps(clean))
        self.assertNotIn("pass@", json.dumps(clean))
        self.assertNotIn("user:pass", json.dumps(clean))
        self.assertIn("channel=a", clean["url"])
        self.assertNotIn("token=abc", clean["url"])
        self.assertEqual(clean["author"], "[REDACTED]")
        self.assertNotIn('a-3-edited', r.sanitize_text('unexpected row: a-3-edited'))
        self.assertEqual(clean["nested"]["password"], "[REDACTED]")
        self.assertEqual(
            clean["nested"]["path"], "/history?channel=a&cursor=older"
        )
        self.assertIsNone(clean["nan"])
        self.assertIsNone(clean["inf"])
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "arm.json"
            r.atomic_write_json(path, payload)
            loaded = json.loads(path.read_text(encoding="utf-8"))
            self.assertEqual(loaded["author"], "[REDACTED]")
            self.assertNotIn("tok-abc", path.read_text(encoding="utf-8"))
            self.assertIsNone(loaded["nan"])
            self.assertIsNone(loaded["inf"])
            self.assertFalse(any(p.name.startswith(".arm.json.tmp") for p in Path(tmp).iterdir()))

    def test_config_digest_ignores_build_created_at(self):
        cfg = {
            "arm_seconds": 1800,
            "build": {"created_at": "a", "chromium": {"version": "x"}},
        }
        first = r.config_digest(cfg)
        cfg["build"]["created_at"] = "b"
        self.assertEqual(first, r.config_digest(cfg))
        cfg["arm_seconds"] = 10
        self.assertNotEqual(first, r.config_digest(cfg))


class EnergyAndSummaryTests(unittest.TestCase):
    def test_energy_wrap_and_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "intel-rapl:0"
            pkg.mkdir()
            (pkg / "name").write_text("package-0\n")
            (pkg / "max_energy_range_uj").write_text("100\n")
            (pkg / "energy_uj").write_text("90\n")
            child = pkg / "intel-rapl:0:0"
            child.mkdir()
            (child / "name").write_text("core\n")
            (child / "max_energy_range_uj").write_text("100\n")
            (child / "energy_uj").write_text("50\n")
            reader = r.EnergyReader(root)
            self.assertEqual(reader.status, "known")
            self.assertEqual(reader.sample()["status"], "known")
            (pkg / "energy_uj").write_text("20\n")
            wrapped = reader.sample()
            self.assertEqual(wrapped["status"], "known")
            self.assertEqual(wrapped["delta_uj"], 30)
            (pkg / "energy_uj").write_text("25\n")
            last = reader.sample()
            self.assertEqual(last["delta_uj"], 5)
            self.assertAlmostEqual(last["total_j"], 35e-6, places=9)

            missing = r.EnergyReader(root / "absent")
            self.assertEqual(missing.status, "unknown")
            self.assertEqual(missing.sample()["status"], "unknown")

            bad_root = Path(tmp) / "bad"
            bad_pkg = bad_root / "intel-rapl:0"
            bad_pkg.mkdir(parents=True)
            (bad_pkg / "name").write_text("package-0\n")
            (bad_pkg / "max_energy_range_uj").write_text("100\n")
            (bad_pkg / "energy_uj").mkdir()  # directory makes read fail
            bad = r.EnergyReader(bad_root)
            self.assertEqual(bad.status, "unknown")
            self.assertIsNone(bad.sample()["total_j"])

    def test_summarize_samples_and_latency(self):
        def sample(t, pss, swap=1.0, cpu=1.0, energy_total=0.0, complete=True, pressure_total=10):
            return {
                "elapsed_seconds": t,
                "pss_mib": pss,
                "swap_pss_mib": swap,
                "processes": 4,
                "renderer_processes": 2,
                "cpu_seconds": cpu,
                "complete": complete,
                "memory_available_mib": 1000.0,
                "swap_used_mib": 5.0,
                "vmstat": {"pswpin": int(t), "pswpout": int(t) * 2, "pgmajfault": 1},
                "pressure": {
                    "cpu": {"some": {"total": pressure_total}},
                    "memory": {"some": {"total": pressure_total}},
                    "io": {"some": {"total": pressure_total}},
                },
                "energy_status": "known",
                "energy_total_j": energy_total,
                "energy_reason": None,
                "sample_overhead_ms": 0.5,
            }

        samples = [
            sample(0, 100, energy_total=0),
            sample(1, 110, cpu=2, energy_total=1, pressure_total=20),
            sample(2, 120, cpu=3, energy_total=2, pressure_total=30),
            sample(3, 130, cpu=4, energy_total=3, pressure_total=40),
        ]
        summary = r.summarize_samples(
            samples,
            interval=1.0,
            gpu_start={"status": "known", "used_mib": 10, "source": "test", "scope": "system"},
            gpu_end={"status": "known", "used_mib": 14, "source": "test", "scope": "system"},
            overheads_ms=[1, 2, 3],
        )
        self.assertEqual(summary["sample_count"], 4)
        self.assertEqual(summary["missing_samples"], 0)
        self.assertAlmostEqual(summary["integrated_pss_mib_seconds"], 345.0, places=3)
        self.assertEqual(summary["median_pss_mib"], 115.0)
        self.assertEqual(summary["peak_pss_mib"], 130.0)
        self.assertEqual(summary["process_count"]["median"], 4)
        self.assertEqual(summary["energy"]["status"], "known")
        self.assertAlmostEqual(summary["energy"]["joules"], 3.0)
        self.assertEqual(summary["gpu"]["delta_mib"], 4.0)
        self.assertEqual(summary["cpu_seconds"], 3.0)
        self.assertEqual(summary["pressure"]["memory_some_stall_us"], 30)
        self.assertEqual(summary["swap_io"]["pswpin_delta"], 3)
        self.assertEqual(summary["sample_overhead_ms"]["max"], 3.0)

        gapped = r.summarize_samples(
            [sample(0, 100), sample(3, 130)], interval=1.0
        )
        self.assertEqual(gapped["missing_samples"], 2)
        self.assertEqual(len(gapped["gaps"]), 1)

        unknown = [copy.deepcopy(sample(0, 100)), copy.deepcopy(sample(1, 100))]
        unknown[1]["energy_status"] = "unknown"
        unknown[1]["energy_total_j"] = None
        unknown[1]["energy_reason"] = "denied"
        summary = r.summarize_samples(unknown, interval=1.0)
        self.assertEqual(summary["energy"]["status"], "unknown")
        self.assertIsNone(summary["energy"]["joules"])

        empty = r.summarize_samples([], interval=1.0)
        self.assertEqual(empty["sample_count"], 0)
        self.assertIsNone(empty["integrated_pss_mib_seconds"])

        lat = r.latency_summary([10, 20, 30, 40, 50, 100])
        self.assertEqual(lat["count"], 6)
        self.assertEqual(lat["median_ms"], 35.0)
        self.assertEqual(lat["p95_ms"], 100.0)

    def test_pressure_schedule(self):
        cfg = {"pressure_sequence": "none", "arm_seconds": 1800}
        self.assertEqual(r.generate_pressure_events(cfg), [])
        cfg = {
            "pressure_sequence": "midpoint",
            "arm_seconds": 1800,
            "pressure_at_ratio": 0.5,
            "pressure_hold_seconds": 60,
        }
        events = r.generate_pressure_events(cfg)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["start_seconds"], 900.0)
        self.assertEqual(events[0]["hold_seconds"], 60.0)
        cfg = {
            "pressure_sequence": "periodic",
            "arm_seconds": 10800,
            "pressure_hold_seconds": 120,
            "pressure_every_seconds": 1800,
        }
        events = r.generate_pressure_events(cfg)
        self.assertEqual(len(events), 5)
        self.assertEqual([e["start_seconds"] for e in events], [1800, 3600, 5400, 7200, 9000])


class ViewContractTests(unittest.TestCase):
    FAKE_VIEW = textwrap.dedent(
        """\
        #!/usr/bin/env python3
        import json, sys
        mode = sys.argv[sys.argv.index('--mode') + 1]
        port = int(sys.argv[sys.argv.index('--port') + 1])
        assert mode in ('native', 'package')
        state = None
        disabled = False
        handoff = False

        def snap(channel, rows, seq=0, next_cursor=None):
            return {
                'tenant': 'demo', 'channel': channel, 'seq': seq,
                'rows': rows, 'next': next_cursor,
            }

        current = None
        for line in sys.stdin:
            action = json.loads(line)['action']
            if action == 'quit':
                print(json.dumps({'ok': True, 'snapshot': None, 'focus': '',
                                  'anchor': None, 'handoff': False, 'error': None}), flush=True)
                break
            if action == 'disable':
                disabled = True
                state = None
                print(json.dumps({'ok': True, 'snapshot': None, 'focus': '',
                                  'anchor': None, 'handoff': False, 'error': None}), flush=True)
                continue
            if disabled:
                print(json.dumps({'ok': False, 'snapshot': None, 'focus': '',
                                  'anchor': None, 'handoff': False, 'error': 'disabled'}), flush=True)
                continue
            if action == 'handoff':
                handoff = True
                print(json.dumps({'ok': True, 'snapshot': None, 'focus': 'handoff',
                                  'anchor': None, 'handoff': True, 'error': None}), flush=True)
                continue
            if action == 'restore':
                handoff = False
                print(json.dumps({'ok': True, 'snapshot': state, 'focus': 'a',
                                  'anchor': 3, 'handoff': False, 'error': None}), flush=True)
                continue
            if action == 'a':
                state = snap('a', [
                    {'id': 3, 'revision': 1, 'author': 'Ada', 'text': 'a-3'},
                    {'id': 4, 'revision': 1, 'author': 'Ada', 'text': 'a-4'},
                ], next_cursor='older')
                print(json.dumps({'ok': True, 'snapshot': state, 'focus': 'a',
                                  'anchor': 3, 'handoff': False, 'error': None}), flush=True)
            else:
                print(json.dumps({'ok': False, 'snapshot': None, 'focus': '',
                                  'anchor': None, 'handoff': False, 'error': 'no'}), flush=True)
        """
    )

    def test_fake_view_contract_and_validation(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "fake-view"
            write_executable(binary, self.FAKE_VIEW)
            client = r.ViewClient(binary, "native", 12345, timeout=2, startup_grace=0.05)
            client.start()
            try:
                self.assertTrue(client.greeting_checked)
                self.assertIsNone(client.early_stdout)
                reply, elapsed = client.send("a")
                self.assertGreaterEqual(elapsed, 0)
                self.assertTrue(reply["ok"])
                self.assertEqual(reply["snapshot"], r.EXPECTED[0])
                self.assertEqual(
                    r.validate_view_action_reply(reply, "a", r.EXPECTED[0]), []
                )
                self.assertTrue(
                    r.validate_view_action_reply(reply, "a", r.EXPECTED[1])
                )
                handoff, _ = client.send("handoff")
                self.assertTrue(handoff["handoff"])
                self.assertEqual(
                    r.validate_view_action_reply(handoff, "handoff", r.EXPECTED[0]),
                    [],
                )
                restore, _ = client.send("restore")
                self.assertFalse(restore["handoff"])
                disabled, _ = client.send("disable")
                self.assertTrue(disabled["ok"])
                denied, _ = client.send("a")
                self.assertFalse(denied["ok"])
                self.assertIsNone(denied["snapshot"])
                info = client.quit()
                self.assertEqual(info["returncode"], 0)
            finally:
                client.stop()

    def test_view_rejects_greeting_extra_keys_and_bad_anchor(self):
        with tempfile.TemporaryDirectory() as tmp:
            greeting = Path(tmp) / "greeting-view"
            write_executable(
                greeting,
                "#!/usr/bin/env python3\nprint('{\"ok\":true}', flush=True)\n",
            )
            client = r.ViewClient(greeting, "package", 1, timeout=1, startup_grace=0.2)
            with self.assertRaises(r.ProtocolError):
                client.start()
            client.stop()

            extra = Path(tmp) / "extra-view"
            write_executable(
                extra,
                "#!/usr/bin/env python3\nimport sys\nsys.stdin.readline()\n"
                "print('{\"ok\":true,\"snapshot\":null,\"focus\":\"\",\"anchor\":null,"
                "\"handoff\":false,\"error\":null,\"extra\":1}', flush=True)\n",
            )
            client = r.ViewClient(extra, "package", 1, timeout=1, startup_grace=0.05)
            client.start()
            with self.assertRaises(r.ProtocolError):
                client.send("a")
            client.stop()

            self.assertTrue(
                r.validate_view_action_reply(
                    {
                        "ok": True,
                        "snapshot": r.EXPECTED[0],
                        "focus": "a",
                        "anchor": 999,
                        "handoff": False,
                        "error": None,
                    },
                    "a",
                    r.EXPECTED[0],
                )
            )
            self.assertTrue(
                r.validate_view_action_reply(
                    {
                        "ok": True,
                        "snapshot": r.EXPECTED[0],
                        "focus": "a",
                        "anchor": 3,
                        "handoff": True,
                        "error": None,
                    },
                    "a",
                    r.EXPECTED[0],
                )
            )


class B2Tests(unittest.TestCase):
    class FakePage:
        def __init__(self, evidence, closed=False):
            self.evidence = evidence
            self.closed = closed
            self.close_calls = 0

        def is_closed(self):
            return self.closed

        def close(self):
            self.close_calls += 1
            self.closed = True

        def evaluate(self, script, *args):
            if isinstance(self.evidence, Exception):
                raise self.evidence
            return copy.deepcopy(self.evidence)

    CLEAN = {
        "origin_ok": True,
        "path": "/",
        "readyState": "complete",
        "has_message_list": True,
        "rows": 2,
        "dirty_inputs": 0,
        "active_media": 0,
        "password_fields": 0,
        "downloads": 0,
        "failed_status": False,
    }

    def test_inspect_and_release_clean_only(self):
        page = self.FakePage(self.CLEAN)
        info = r.inspect_b2_page(page, "http://127.0.0.1:9")
        self.assertTrue(info["resolved"])
        self.assertTrue(info["eligible_clean"])
        release = r.b2_release_page(page, "http://127.0.0.1:9", "test")
        self.assertTrue(release["performed"])
        self.assertTrue(release["eligible_check"]["eligible_clean"])
        self.assertEqual(page.close_calls, 1)

        dirty = copy.deepcopy(self.CLEAN)
        dirty["dirty_inputs"] = 1
        dirty_page = self.FakePage(dirty)
        release = r.b2_release_page(dirty_page, "http://127.0.0.1:9", "test")
        self.assertFalse(release["performed"])
        self.assertEqual(release["skipped_reason"], "not_eligible_clean")
        self.assertEqual(dirty_page.close_calls, 0)

        for key, value in (
            ("origin_ok", False),
            ("path", "/evil"),
            ("readyState", "loading"),
            ("has_message_list", False),
            ("rows", 0),
            ("active_media", 1),
            ("password_fields", 1),
            ("downloads", 1),
            ("failed_status", True),
        ):
            bad = copy.deepcopy(self.CLEAN)
            bad[key] = value
            self.assertFalse(
                r.inspect_b2_page(self.FakePage(bad), "http://127.0.0.1:9")[
                    "eligible_clean"
                ]
            )
        unknown = r.inspect_b2_page(self.FakePage(RuntimeError("boom")), "x")
        self.assertFalse(unknown["resolved"])
        self.assertFalse(unknown["eligible_clean"])
        self.assertFalse(r.b2_release_page(None, "x", "none")["performed"])

    def test_freeze_skips_ineligible(self):
        class Session:
            def __init__(self):
                self.sent = []
                self.detached = False

            def send(self, method, params=None):
                self.sent.append((method, params))

            def detach(self):
                self.detached = True

        class Context:
            def __init__(self, session):
                self.session = session
                self.calls = 0

            def new_cdp_session(self, page):
                self.calls += 1
                return self.session

        dirty = copy.deepcopy(self.CLEAN)
        dirty["dirty_inputs"] = 1
        session = Session()
        context = Context(session)
        record, got = r.freeze_b2_page(
            context, self.FakePage(dirty), "http://127.0.0.1:9", "p"
        )
        self.assertFalse(record["performed"])
        self.assertIsNone(got)
        self.assertEqual(context.calls, 0)

        session = Session()
        context = Context(session)
        record, got = r.freeze_b2_page(
            context, self.FakePage(self.CLEAN), "http://127.0.0.1:9", "p"
        )
        self.assertTrue(record["performed"])
        self.assertIs(got, session)
        self.assertEqual(session.sent[0][1], {"state": "frozen"})


def make_arm(
    label: str,
    role: str,
    scenario: str,
    *,
    pss: float = 900.0,
    switch: float = 20.0,
    completion: float = 400.0,
    input_ms: float = 50.0,
    energy: float = 120.0,
    energy_status: str = "known",
    paint: str = "known",
    missing_samples: int = 0,
    incomplete_samples: int = 0,
    restore_count: int = 6,
    restore_p95: float = 300.0,
    site_script: str = "executed",
    renderer: str = "present",
    parity: bool = True,
    b2_verified: bool = True,
    cold_ms: float = 500.0,
) -> dict:
    implementation, sequence, lifecycle = scenario.split(":")
    restore_p95_value = restore_p95 if restore_count else None
    paint_p95_switch = switch + 20.0 if paint == "known" else None
    paint_p95_input = input_ms + 10.0 if paint == "known" else None
    summary = {
        "ok": True,
        "arm": role,
        "scenario": scenario,
        "diagnostic": False,
        "arm_seconds": 1800.0,
        "metrics": {
            "integrated_pss_mib_seconds": pss,
            "median_pss_mib": pss / 1800.0,
            "peak_pss_mib": pss / 1500.0,
            "samples": {
                "sample_count": 1800,
                "expected_samples": 1800,
                "missing_samples": missing_samples,
                "gaps": [{"gap": 1}] if missing_samples else [],
                "incomplete_samples": incomplete_samples,
            },
            "energy": {
                "status": energy_status,
                "joules": energy if energy_status == "known" else None,
                "reason": None if energy_status == "known" else "energy unavailable",
            },
        },
        "latency": {
            "completion": {
                "count": 60,
                "median_ms": completion,
                "p95_ms": completion + 10,
                "cold_ms": cold_ms,
                "warm_median_ms": completion,
            },
            "channel_switch": {
                "count": 100,
                "median_ms": switch,
                "p95_ms": switch,
                "input_to_paint": {
                    "count": 100 if paint == "known" else 0,
                    "p95_ms": paint_p95_switch,
                    "status": paint,
                },
            },
            "input": {
                "count": 100,
                "median_ms": input_ms,
                "p95_ms": input_ms,
                "input_to_paint": {
                    "count": 100 if paint == "known" else 0,
                    "p95_ms": paint_p95_input,
                    "status": paint,
                },
            },
            "restore": {
                "count": restore_count,
                "median_ms": restore_p95_value,
                "p95_ms": restore_p95_value,
            },
        },
        "coverage": {
            "attempts": 60,
            "completed_attempts": 60,
            "failed_attempts": 0,
            "handoffs": 60,
            "completed_l3_tasks": 60 if role in ("B", "C") else 0,
            "completed_l0_tasks": 60 if role == "A" else 0,
            "unsupported_handoff_tasks": 60,
            "time_at_l0_seconds": 1.0,
            "failure_reasons": [],
        },
        "parity": {"passed": parity, "failures": [] if parity else ["mismatch"]},
        "instrumentation": {
            "site_script_execution": {"status": site_script},
            "renderer_residency": {"status": renderer},
            "paint": {"status": paint},
        },
        "b2": {
            "eligible_clean_only": True,
            "violations": [],
            "verified": b2_verified,
            "setup_release_required": role == "C" and lifecycle == "warm",
            "setup_release_ok": True,
            "pressure_verified": True,
        },
        "failures": [],
    }
    return {
        "schema": "ozma.w6.matched.arm.v1",
        "ok": True,
        "task": {
            "label": label,
            "arm": role,
            "scenario": scenario,
            "implementation": implementation,
            "sequence": sequence,
            "lifecycle": lifecycle,
        },
        "summary": summary,
    }


def make_scenario_arms(
    scenario: str,
    *,
    c_pss: float = 700.0,
    b_pss: float = 800.0,
    c_switch: float = 15.0,
    b_switch: float = 18.0,
    **kwargs,
) -> dict:
    implementation, sequence, lifecycle = scenario.split(":")
    if "restore_count" not in kwargs:
        kwargs["restore_count"] = 6 if sequence == "mixed" else 0
    if kwargs["restore_count"] == 0:
        kwargs["restore_p95"] = 0.0
    aa = []
    for pair in range(6):
        first = make_arm(f"aa-{pair+1}-first-A", "A", scenario, pss=1000.0, switch=100.0, **kwargs)
        # AA noise: pss delta 5, switch delta 2, completion delta 3, input delta 1, energy delta 0.5
        second = make_arm(
            f"aa-{pair+1}-second-A",
            "A",
            scenario,
            pss=1005.0,
            switch=102.0,
            completion=403.0,
            input_ms=51.0,
            energy=120.5,
            **kwargs,
        )
        aa.append([first, second])
    abc = []
    for block in range(6):
        order = r.PERMUTATIONS[block]
        arms = {}
        for role in order:
            if role == "A":
                arms[role] = make_arm(
                    f"abc-{block+1}-{role}",
                    role,
                    scenario,
                    pss=1000.0,
                    switch=100.0,
                    completion=400.0,
                    input_ms=50.0,
                    energy=120.0,
                    **kwargs,
                )
            elif role == "B":
                arms[role] = make_arm(
                    f"abc-{block+1}-{role}",
                    role,
                    scenario,
                    pss=b_pss,
                    switch=b_switch,
                    completion=400.0,
                    input_ms=50.0,
                    energy=120.0,
                    **kwargs,
                )
            else:
                arms[role] = make_arm(
                    f"abc-{block+1}-{role}",
                    role,
                    scenario,
                    pss=c_pss,
                    switch=c_switch,
                    completion=400.0,
                    input_ms=50.0,
                    energy=120.0,
                    **kwargs,
                )
        abc.append(arms)
    return {"aa": aa, "abc": abc}


class DecisionTests(unittest.TestCase):
    def test_supported_and_rollup(self):
        scenario = "native:mixed:cold"
        arms = make_scenario_arms(scenario)
        decision = r.evaluate_scenario(scenario, arms, FULL_CONFIG)
        self.assertFalse(decision["fail_closed"])
        self.assertEqual(decision["reasons"], [])
        for role in ("B", "C"):
            self.assertEqual(decision["claims"]["speed"][role]["status"], "supported")
            self.assertEqual(decision["claims"]["memory"][role]["status"], "supported")
            self.assertTrue(decision["claims"]["speed"][role]["claim_supported"])
        self.assertFalse(decision["stop_adapter_expansion"])
        self.assertTrue(decision["parity"]["passed"])
        self.assertIn("coverage", decision)
        self.assertIn("pss_range", decision["aa_noise"])

        # Full four-scenario rollup is supported only when every scenario supports.
        decisions = {}
        for seq in r.SEQUENCES:
            for lifecycle in r.LIFECYCLES:
                key = f"native:{seq}:{lifecycle}"
                decisions[key] = r.evaluate_scenario(
                    key, make_scenario_arms(key), FULL_CONFIG
                )
        rollup = r.evaluate_implementation("native", decisions, config=FULL_CONFIG)
        self.assertFalse(rollup["partial"])
        self.assertEqual(rollup["speed"]["C"]["status"], "supported")
        self.assertEqual(rollup["memory"]["C"]["status"], "supported")

        partial = r.evaluate_implementation(
            "native", {scenario: decision}, config=FULL_CONFIG
        )
        self.assertTrue(partial["partial"])
        self.assertEqual(partial["speed"]["C"]["status"], "inconclusive")
        self.assertEqual(len(partial["missing_scenarios"]), 3)

    def test_missing_energy_paint_and_samples_fail_closed(self):
        scenario = "native:mixed:cold"
        for kwargs, reason in (
            ({"energy_status": "unknown"}, "missing_energy"),
            ({"paint": "unknown"}, "missing_paint"),
            ({"missing_samples": 1}, "missing_or_gapped_samples"),
            ({"incomplete_samples": 1}, "incomplete_pss_samples"),
            ({"site_script": "unknown"}, "missing_site_script_instrumentation"),
            ({"renderer": "unknown"}, "missing_renderer_instrumentation"),
            ({"b2_verified": False}, "b2_pressure_unverified"),
            ({"restore_count": 0}, "insufficient_restore_samples"),
        ):
            arms = make_scenario_arms(scenario, **kwargs)
            decision = r.evaluate_scenario(scenario, arms, FULL_CONFIG)
            self.assertIn(reason, decision["blockers"], kwargs)
            self.assertTrue(decision["fail_closed"], kwargs)
            for role in ("B", "C"):
                for kind in ("speed", "memory"):
                    self.assertEqual(
                        decision["claims"][kind][role]["status"],
                        "inconclusive",
                        (kwargs, role, kind),
                    )
                    self.assertFalse(
                        decision["claims"][kind][role]["claim_supported"]
                    )

    def test_diagnostic_and_short_run_inconclusive(self):
        scenario = "package:read-only:cold"
        arms = make_scenario_arms(scenario, restore_count=0)
        for config in (
            {**FULL_CONFIG, "diagnostic": True},
            {**FULL_CONFIG, "arm_seconds": 30.0},
        ):
            decision = r.evaluate_scenario(scenario, arms, config)
            self.assertIn("diagnostic_or_short_run", decision["blockers"])
            self.assertEqual(
                decision["claims"]["memory"]["C"]["status"], "inconclusive"
            )
            self.assertTrue(decision["fail_closed"])
        # Full read-only scenario needs no restore samples.
        decision = r.evaluate_scenario(scenario, arms, FULL_CONFIG)
        self.assertNotIn("insufficient_restore_samples", decision["blockers"])
        self.assertEqual(decision["claims"]["memory"]["C"]["status"], "supported")

    def test_fewer_than_five_blocks_and_c_loses_after_handoff(self):
        scenario = "native:mixed:cold"
        arms = make_scenario_arms(scenario, c_pss=1006.0)
        for block in arms["abc"]:
            block["C"]["summary"]["metrics"]["integrated_pss_mib_seconds"] = 1006.0
        decision = r.evaluate_scenario(scenario, arms, FULL_CONFIG)
        self.assertEqual(
            decision["claims"]["memory"]["C"]["status"], "not_supported"
        )
        self.assertTrue(decision["stop_adapter_expansion"])
        self.assertFalse(decision["claims"]["memory"]["C"]["claim_supported"])

        # Parity failure blocks every claim regardless of speed/memory.
        arms = make_scenario_arms(scenario)
        arms["abc"][0]["B"]["summary"]["parity"] = {"passed": False, "failures": ["bad"]}
        decision = r.evaluate_scenario(scenario, arms, FULL_CONFIG)
        self.assertFalse(decision["parity"]["passed"])
        self.assertEqual(decision["claims"]["memory"]["C"]["status"], "not_supported")

    def test_only_b_latency_reported_separately(self):
        scenario = "native:read-only:cold"
        arms = make_scenario_arms(
            scenario, b_switch=15.0, c_switch=100.0, restore_count=0, restore_p95=0.0
        )
        decision = r.evaluate_scenario(scenario, arms, FULL_CONFIG)
        self.assertEqual(decision["claims"]["speed"]["B"]["status"], "supported")
        self.assertEqual(decision["claims"]["speed"]["C"]["status"], "not_supported")
        decisions = {scenario: decision}
        rollup = r.evaluate_implementation("native", decisions, config=FULL_CONFIG)
        # Partial rollup always inconclusive, but per-scenario distinction remains.
        self.assertEqual(
            decision["claims"]["speed"]["B"]["status"], "supported"
        )


class ViewProcessTests(unittest.TestCase):
    def test_collect_arms_keys_do_not_collide_across_scenarios(self):
        tasks = r.build_schedule(
            r.ScheduleFilter(
                scenarios=("native:mixed:cold", "native:read-only:cold"),
                block_kinds=("aa",),
                block_indices=(1,),
            )
        )
        self.assertEqual(len(tasks), 4)
        self.assertEqual(len({task.key for task in tasks}), 4)
        results = {
            task.key: {"ok": True, "task": task.as_dict(), "tag": task.scenario}
            for task in tasks
        }
        scenarios = r.collect_arms_into_scenarios(tasks, results)
        self.assertEqual(set(scenarios), {"native:mixed:cold", "native:read-only:cold"})
        for key, arms in scenarios.items():
            self.assertEqual(len(arms["aa"]), 1)
            self.assertEqual(len(arms["aa"][0]), 2)
            self.assertTrue(all(arm["tag"] == key for arm in arms["aa"][0]))

    def test_checkpoint_path_and_load(self):
        task = r.smoke_task()
        with tempfile.TemporaryDirectory() as tmp:
            path = r.arm_checkpoint_path(Path(tmp), task)
            self.assertIn("native-mixed-cold", str(path))
            cfg = {"arm_seconds": 1}
            digest = r.config_digest(cfg)
            r.atomic_write_json(
                path,
                {
                    "schema": "ozma.w6.matched.arm.v1",
                    "config_digest": digest,
                    "task": task.as_dict(),
                    "ok": True,
                },
            )
            loaded = r.load_checkpoint(path, digest, task)
            self.assertIsNotNone(loaded)
            self.assertIsNone(r.load_checkpoint(path, "other", task))


if __name__ == "__main__":
    unittest.main()
