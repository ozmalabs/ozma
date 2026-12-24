"""Offline checks of the archived J14 evidence; no engine or build required."""
import hashlib
import importlib.util
import json
import unittest

from run_capture import J13, OUT, PLAN, capture, check, read

spec = importlib.util.spec_from_file_location('archived_capture_tests', J13 / 'test_capture.py')
archive = importlib.util.module_from_spec(spec)
spec.loader.exec_module(archive)
sha = capture.sha256_file


class Plan(unittest.TestCase):
    def test_declared_inputs(self):
        plan = read(PLAN)
        self.assertEqual(plan['order'], ['D1', 'D2'])
        self.assertEqual(plan['workload'], read(J13 / 'plan.json')['workload'])
        self.assertEqual(sha(PLAN), sha(OUT / 'plan.json'))
        self.assertEqual(read(OUT / 'plan_freeze.json')['plan_sha256'], sha(PLAN))
        for name, digest in plan['j13_sha256'].items():
            self.assertEqual(sha(J13 / name), digest)
        self.assertEqual(sha(OUT / 'pins_before.json'), sha(J13 / 'results/pins_before.json'))

    def test_reject_changes(self):
        for key, value in [('arm', 'default'), ('node_options', ['--expose-gc']),
                           ('policy', 'fixed'), ('order_index', 1)]:
            plan = read(PLAN)
            plan['arms'][0][key] = value
            with self.assertRaisesRegex(SystemExit, 'unexpected J14 plan'):
                check(plan)


class Evidence(unittest.TestCase):
    def test_sequence(self):
        previous = read(OUT / 'plan_freeze.json')['frozen_utc']
        for name in ['smoke', 'D1', 'D2']:
            status = read(OUT / name / 'status.json')
            self.assertLessEqual(previous, status['start'])
            self.assertLess(status['start'], status['end'])
            self.assertEqual(status['exit_status'], 0)
            previous = status['end']
        self.assertTrue(read(OUT / 'run_summary.json')['pins_after']['ok'])

    def verify_arm(self, name, arm, turns, index):
        dest = OUT / name
        summary = read(dest / 'summary.json')
        self.assertTrue(summary['ok'])
        self.assertEqual(sha(dest / 'report.json'), summary['report_sha256'])
        self.assertEqual(sha(dest / 'context.json'), summary['context_sha256'])
        self.assertLess((dest / 'context.json').stat().st_size, 50_000_000)
        r = read(dest / 'report.json')
        self.assertEqual(r['pins'], read(J13 / 'results/A1/report.json')['pins'])
        self.assertEqual(r['integrity_after']['engine_sha256_after'], r['pins']['engine']['sha256'])
        for key, value in dict(arm=arm, j14_arm=arm, j14_policy='default', node_options=[],
                               j14_order_index=index, j14_arm_order=['D1', 'D2'],
                               j14_plan_sha256=sha(PLAN), arm_limit_seconds=4500,
                               turns_completed=turns, lines_per_response=1000,
                               max_prompt_tokens_env=1000000, tool_grants=[],
                               diagnostic_disqualified_from_performance_comparisons=True,
                               original_pins_preserved=True, completed=True).items():
            self.assertEqual(r[key], value, key)
        self.assertFalse(any(r['credentials'].values()))
        self.assertEqual(r['network']['interfaces'], ['lo'])
        self.assertEqual(r['network']['external_connect'], 'denied')
        self.assertTrue(r['workspace']['disposable_cleaned'])
        self.assertTrue(r['completion_checks']['ok'])
        self.assertTrue(r['confirmation_memory_hook']['all_ok'])
        self.assertEqual(read(OUT / f'hooks/{arm}.json')['summary'], r['confirmation_memory_hook'])
        context = read(dest / 'context.json')
        archive.validate_context_sidecar(context, arm, turns)
        self.assertTrue(capture.observer_checks(context, r)['all_required_ok'])
        digest = hashlib.sha256(json.dumps(context, sort_keys=True).encode()).hexdigest()
        self.assertEqual(digest, r['observer_sidecar_sha256'])

    def test_smoke(self):
        self.verify_arm('smoke', 'S1', 70, -1)

    def test_repeats(self):
        for i, arm in enumerate(['D1', 'D2']):
            with self.subTest(arm=arm):
                self.verify_arm(arm, arm, 650, i)

    def test_audit(self):
        summary = read(OUT / 'audits/audit_summary.json')
        result = OUT / 'audits/D1_D2.json'
        self.assertEqual(summary['output_sha256'], sha(result))
        self.assertEqual(summary['tool_sha256'], read(J13 / 'plan.json')['reuse']['timeline_cli_sha256'])
        self.assertEqual(summary['default_first_order'], ['D1', 'D2'])
        self.assertEqual(summary['input_sha256'], [sha(OUT / a / 'report.json') for a in ['D1', 'D2']])
        self.assertEqual([r['metrics']['arm'] for r in read(result)['reports']], ['D1', 'D2'])
        self.assertEqual(summary['status'], read(result)['status'])
        self.assertTrue(summary['pins_before']['ok'] and summary['pins_after']['ok'])

    def test_sanitization(self):
        for path in OUT.rglob('*.json'):
            archive.assert_sanitized(path.read_text())
