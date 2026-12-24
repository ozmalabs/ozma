#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Positive/negative tests for check_proxy_differences.py."""
import copy
import importlib.util
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHECKER = HERE / "check_proxy_differences.py"
spec = importlib.util.spec_from_file_location("check_proxy_differences", CHECKER)
check_mod = importlib.util.module_from_spec(spec)
sys.modules["check_proxy_differences"] = check_mod
spec.loader.exec_module(check_mod)


def make_fixture(root: Path, *, full=False) -> tuple[Path, Path]:
    baseline = root / "baseline"
    edge = root / "edge"
    baseline.mkdir()
    edge.mkdir()
    expected = check_mod.FULL_EXPECTED if full else check_mod.EXPECTED
    scenarios = list(expected)
    if full:
        scenarios = [p.stem for p in check_mod.DEFAULT_BASELINE.glob("[0-9][0-9]-*.json")]
    for scenario in check_mod.KNOWN_D4_STREAM_URL:
        if scenario not in scenarios:
            scenarios.append(scenario)
    for scenario in scenarios:
        step_map = expected.get(scenario, {})
        d4_map = check_mod.KNOWN_D4_STREAM_URL.get(scenario, {})
        max_step = max([1, *step_map.keys(), *d4_map.keys()])
        if scenario == "09-users-scopes":
            max_step = 40
        bsteps, esteps = [], []
        for idx in range(1, max_step + 1):
            step = {
                "index": idx,
                "name": f"step {idx}",
                "do": "http",
                "request": {"method": "GET", "path": "/api/v1/nodes"},
                "response": {"status": 200, "content_type": "application/json", "body": {"ok": True}},
                "events": [],
                "state": "unchanged",
            }
            paths = step_map.get(idx)
            if paths:
                if any(p.startswith("/nodes/") for p in paths):
                    max_node = max(int(p.split("/")[2]) for p in paths if p.startswith("/nodes/"))
                    bnodes, enodes = [], []
                    for i in range(max_node + 1):
                        path = f"/nodes/{i}/stream_url"
                        if path in paths:
                            node_id = paths[path]
                            base_url = "http://192.0.2.10:7382/stream/stream.m3u8"
                            bnodes.append({"id": node_id, "host": "192.0.2.10", "api_port": 7382, "stream_url": base_url})
                            enodes.append({"id": node_id, "host": "192.0.2.10", "api_port": 7382,
                                           "stream_url": check_mod.expected_proxy_url(node_id)})
                        else:
                            bnodes.append({"id": f"node-{i}", "host": "192.0.2.20", "api_port": 7382})
                            enodes.append({"id": f"node-{i}", "host": "192.0.2.20", "api_port": 7382})
                    bbody, ebody = {"nodes": bnodes}, {"nodes": enodes}
                else:
                    node_id = paths["/stream_url"]
                    bbody = {"id": node_id, "host": "192.0.2.10", "api_port": 7382,
                             "stream_url": "http://192.0.2.10:7382/stream/stream.m3u8"}
                    ebody = {"id": node_id, "host": "192.0.2.10", "api_port": 7382,
                             "stream_url": check_mod.expected_proxy_url(node_id)}
                bstep = copy.deepcopy(step)
                estep = copy.deepcopy(step)
                bstep["response"]["body"] = bbody
                estep["response"]["body"] = ebody
            elif scenario == "09-users-scopes" and idx == 40:
                bstep, estep = copy.deepcopy(bsteps[19]), copy.deepcopy(esteps[19])
                for item in (bstep, estep):
                    item.update(index=40, name="deleted user's JWT still reads nodes")
                estep["response"].update(status=401, body={"auth_enabled": True, "error": "Authentication required"})
            elif idx in d4_map:
                bstep = copy.deepcopy(step)
                estep = copy.deepcopy(step)
                if idx in (13, 30):
                    bstep["response"]["body"] = {"nodes": []}
                    estep["response"]["body"] = {"nodes": [
                        {"id": check_mod.HW, "host": "192.0.2.10", "api_port": 7382,
                         "stream_url": check_mod.expected_proxy_url(check_mod.HW)},
                        {"id": "vm-1._ozma._udp.local.", "host": "192.0.2.20", "api_port": 7382},
                        {"id": check_mod.DESK, "host": "192.0.2.30", "api_port": 7382,
                         "stream_url": check_mod.expected_proxy_url(check_mod.DESK)},
                    ]}
                else:
                    bstep["response"]["body"] = {"nodes": {}}
                    estep["response"]["body"] = {"nodes": {
                        check_mod.HW: {"id": check_mod.HW, "host": "192.0.2.10", "api_port": 7382,
                                       "stream_url": "http://192.0.2.10:7382/stream/stream.m3u8"},
                        check_mod.DESK: {"id": check_mod.DESK, "host": "192.0.2.30", "api_port": 7382,
                                         "stream_url": "http://192.0.2.30:7382/stream/stream.m3u8"},
                        "vm-1._ozma._udp.local.": {"id": "vm-1._ozma._udp.local.",
                                                    "host": "192.0.2.20", "api_port": 7382},
                    }}
            else:
                bstep = step
                estep = copy.deepcopy(step)
            if full and idx in {"02-reregister": (6, 12), "15-node-fields": (3, 15)}.get(scenario, ()):
                for item in (bstep, estep):
                    item["response"]["body"]["node_id"] = check_mod.HW
                estep["events"] = [{"type": "org.ozma.controller.core.node.updated", "node": {
                    "id": check_mod.HW, "stream_url": check_mod.expected_proxy_url(check_mod.HW)}}]
            bsteps.append(bstep)
            esteps.append(estep)
        (baseline / f"{scenario}.json").write_text(json.dumps({"steps": bsteps}, indent=2))
        (edge / f"{scenario}.json").write_text(json.dumps({"steps": esteps}, indent=2))
    return baseline, edge


class FullSuiteTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.baseline, self.edge = make_fixture(Path(tmp.name), full=True)

    def check(self):
        return check_mod.check(self.edge, self.baseline, all_c0=True)

    def test_full_suite(self):
        self.assertEqual(self.check(), (17, 21, 3, 6, []))

    def test_missing_or_unsafe_event(self):
        path = self.edge / '02-reregister.json'
        record = json.loads(path.read_text())
        events = record['steps'][5]['events']
        events[0]['node']['stream_url'] = 'http://example.invalid/'
        path.write_text(json.dumps(record))
        self.assertIn('direct origin', str(self.check()[-1]))
        events.clear()
        path.write_text(json.dumps(record))
        self.assertIn('expected event proxy', str(self.check()[-1]))

    def test_missing_nonproxy_scenario(self):
        (self.edge / '16-node-sessions-errors.json').unlink()
        with self.assertRaisesRegex(check_mod.CheckFailure, 'missing record'):
            self.check()

    def test_d3_rejects_leaked_url(self):
        path = self.edge / '09-users-scopes.json'
        record = json.loads(path.read_text())
        record['steps'][39]['response']['body']['stream_url'] = 'http://example.invalid/'
        path.write_text(json.dumps(record))
        self.assertIn('D3', str(self.check()[-1]))

    def test_unexpected_frame_url(self):
        path = self.edge / '10-auth-disabled.json'
        record = json.loads(path.read_text())
        record['steps'][0]['response']['first_frame'] = {'stream_url': 'http://example.invalid/'}
        path.write_text(json.dumps(record))
        self.assertIn('outside response body', str(self.check()[-1]))


class CheckProxyDifferencesTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="ozma-proxy-diff-test-")
        self.root = Path(self._tmp.name)
        self.baseline, self.edge = make_fixture(self.root)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_check(self) -> subprocess.CompletedProcess:
        env = {k: v for k, v in __import__("os").environ.items() if not k.startswith("OZMA_")}
        return subprocess.run(
            [sys.executable, str(CHECKER), "--edge-dir", str(self.edge),
             "--baseline-dir", str(self.baseline)],
            capture_output=True, text=True, env=env, timeout=30,
        )

    def edit_record(self, directory: Path, scenario: str, change) -> None:
        path = directory / f"{scenario}.json"
        record = json.loads(path.read_text())
        change(record)
        path.write_text(json.dumps(record, indent=2))

    def test_positive_fixture_passes_exact_13_steps_17_fields(self) -> None:
        p = self.run_check()
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("PASS: exact 13 proxy steps / 17 stream_url fields verified", p.stdout)

    def test_rejects_direct_origin_candidate(self) -> None:
        def change(rec):
            rec["steps"][10]["response"]["body"]["nodes"][0]["stream_url"] = \
                "http://192.0.2.99:7382/stream/stream.m3u8"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("direct origin/scheme not allowed", p.stderr)

    def test_rejects_traversal_candidate(self) -> None:
        def change(rec):
            rec["steps"][11]["response"]["body"]["stream_url"] = \
                "/api/v1/streams/../hls/stream.m3u8"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("unsafe traversal/separator characters", p.stderr)

    def test_rejects_wrong_node_candidate(self) -> None:
        def change(rec):
            rec["steps"][11]["response"]["body"]["stream_url"] = \
                "/api/v1/streams/desk-1._ozma._udp.local./hls/stream.m3u8"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("expected proxy", p.stderr)

    def test_rejects_query_on_candidate(self) -> None:
        def change(rec):
            rec["steps"][11]["response"]["body"]["stream_url"] += "?x=1"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("query/fragment not allowed", p.stderr)

    def test_rejects_extra_proxy_path_in_expected_step(self) -> None:
        def change(rec):
            rec["steps"][10]["response"]["body"]["nodes"][1]["stream_url"] = \
                "/api/v1/streams/wrong-extra.node/hls/stream.m3u8"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("extra stream_url drift", p.stderr)

    def test_rejects_missing_expected_change(self) -> None:
        def change(rec):
            node = rec["steps"][2]["response"]["body"]["nodes"][0]
            node["stream_url"] = f"http://{node['host']}:{node['api_port']}/stream/stream.m3u8"
        self.edit_record(self.edge, "04-focus", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("missing expected proxy changes", p.stderr)

    def test_rejects_extra_proxy_only_drift_outside_expected(self) -> None:
        def change(rec):
            rec["steps"][0]["response"]["body"]["stream_url"] = \
                "/api/v1/streams/extra._ozma._udp.local./hls/stream.m3u8"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("unexpected stream_url drift outside expected/D4 steps", p.stderr)

    def test_rejects_unrelated_change_in_expected_step(self) -> None:
        def change(rec):
            rec["steps"][11]["response"]["body"]["unrelated"] = "drift"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("unrelated drift", p.stderr)

    def test_rejects_wrong_node_identity(self) -> None:
        def change(rec):
            body = rec["steps"][11]["response"]["body"]
            body["id"] = "other-node._ozma._udp.local."
            body["stream_url"] = "/api/v1/streams/other-node._ozma._udp.local./hls/stream.m3u8"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("node identity", p.stderr)

    def test_rejects_absent_expected_step_even_when_both_omit(self) -> None:
        for directory in (self.baseline, self.edge):
            rec = json.loads((directory / "01-register-profiles.json").read_text())
            rec["steps"] = [s for s in rec["steps"] if s["index"] != 12]
            (directory / "01-register-profiles.json").write_text(json.dumps(rec, indent=2))
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("missing expected step", p.stderr)
        self.assertIn("step 12", p.stderr)

    def test_rejects_duplicate_expected_step_on_both_sides(self) -> None:
        for directory in (self.baseline, self.edge):
            path = directory / "01-register-profiles.json"
            rec = json.loads(path.read_text())
            step = copy.deepcopy(next(s for s in rec["steps"] if s["index"] == 12))
            rec["steps"].append(step)
            path.write_text(json.dumps(rec, indent=2))
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("duplicate step index 12", p.stderr)

    def test_rejects_duplicate_expected_field_in_json_on_both_sides(self) -> None:
        for directory in (self.baseline, self.edge):
            path = directory / "01-register-profiles.json"
            text = path.read_text()
            m = re.search(r'("stream_url":\s*"[^"]*")', text)
            self.assertIsNotNone(m)
            text = text[:m.start()] + m.group(1) + ", " + m.group(1) + text[m.end():]
            path.write_text(text)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("duplicate JSON key", p.stderr)

    def test_rejects_missing_expected_field_on_both_sides(self) -> None:
        for directory in (self.baseline, self.edge):
            path = directory / "04-focus.json"
            rec = json.loads(path.read_text())
            del rec["steps"][2]["response"]["body"]["nodes"][0]["stream_url"]
            path.write_text(json.dumps(rec, indent=2))
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("missing expected proxy changes", p.stderr)

    def test_rejects_arbitrary_url_drift_with_unrelated_change_outside_expected(self) -> None:
        def change(rec):
            body = rec["steps"][0]["response"]["body"]
            body["unrelated"] = "drift"
            body["stream_url"] = "http://evil.example/stream/stream.m3u8"
        self.edit_record(self.edge, "01-register-profiles", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("unexpected stream_url drift outside expected/D4 steps", p.stderr)

    def test_rejects_unsafe_known_d4_url(self) -> None:
        def change(rec):
            rec["steps"][12]["response"]["body"]["nodes"][0]["stream_url"] =                 "http://192.0.2.10:7382/stream/stream.m3u8"
        self.edit_record(self.edge, "11-restart-recovery", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("expected proxy", p.stderr)

    def test_rejects_missing_known_d4_change(self) -> None:
        def change(rec):
            del rec["steps"][12]["response"]["body"]["nodes"][0]["stream_url"]
        self.edit_record(self.edge, "11-restart-recovery", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("missing known D4 stream_url changes", p.stderr)

    def test_rejects_extra_known_d4_stream_url_drift(self) -> None:
        def change(rec):
            rec["steps"][12]["response"]["body"]["nodes"][1]["stream_url"] = \
                "/api/v1/streams/vm-1._ozma._udp.local./hls/stream.m3u8"
        self.edit_record(self.edge, "11-restart-recovery", change)
        p = self.run_check()
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("unexpected D4/extra stream_url drift", p.stderr)

    def test_proxy_url_predicate_quotes_node_ids(self) -> None:
        node_id = "node/with space+plus._ozma._udp.local."
        url = check_mod.expected_proxy_url(node_id)
        self.assertEqual(url, "/api/v1/streams/node%2Fwith%20space%2Bplus._ozma._udp.local./hls/stream.m3u8")
        self.assertEqual(check_mod.check_proxy_url(url, node_id, "/stream_url"), [])
        self.assertTrue(check_mod.check_proxy_url(url.replace("%2F", "/"), node_id, "/stream_url"))
        with self.assertRaises(check_mod.CheckFailure):
            check_mod.expected_proxy_url("bad..id")


if __name__ == "__main__":
    unittest.main()
