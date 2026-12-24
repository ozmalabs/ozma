# SPDX-License-Identifier: AGPL-3.0-only
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_check_proxy_differences import make_fixture
import reconcile_proxy as recon


class ReconciliationTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.gate = Path(tmp.name)
        base, edge = make_fixture(self.gate, full=True)
        direct = self.gate / 'direct'
        direct.mkdir()
        self.edge = edge / '01-register-profiles.json'
        self.base = base / self.edge.name
        harness = recon.judge.load_harness(recon.ROOT / 'tools/controller_migration/core_replay.py')
        self.compare = harness.compare_records
        for folder in (base, edge):
            for path in folder.glob('*.json'):
                record = json.loads(path.read_text())
                record['scenario'] = path.stem[3:]
                path.write_text(json.dumps(record))
                if folder == base:
                    (direct / path.name).write_text(path.read_text())
        baseline = patch.object(recon, 'BASE', base)
        baseline.start()
        self.addCleanup(baseline.stop)
        self.refresh(direct)
        self.refresh(edge)
        self.failures = [f'- edge: unexplained error difference {s} step {i} step {i}: '
                         'body response bodies differ'
                         for s, steps in recon.strict.FULL_EXPECTED.items() for i in steps]
        self.report = self.gate / 'report.md'
        self.save_report()

    def refresh(self, folder):
        comparison = {s: self.compare(recon.strict.load_json(recon.BASE / f'{s}.json'),
                                      recon.strict.load_json(folder / f'{s}.json'))
                      for s in recon.judge.ALL}
        (folder / 'comparison.json').write_text(json.dumps(comparison))

    def save_report(self):
        self.text = 'fixture\nGATE FAIL\n' + '\n'.join(self.failures) + '\n'
        self.report.write_text(self.text)

    def check(self):
        def judge(args):
            self.assertIsNone(args.report)
            print(self.text)
            return 1
        with patch.object(recon.judge, 'cmd_judge', judge):
            return recon.reconcile(self.gate)

    def test_exact(self):
        result = self.check()
        self.assertTrue(result['reconciled'])
        self.assertEqual((result['matched'], result['validated_fields']), (17, 21))
        self.assertEqual(result['raw_gate'], 'FAIL')

    def test_duplicate_replacing_missing(self):
        missing = self.failures.pop()
        self.failures.append(self.failures[0])
        self.save_report()
        result = self.check()
        self.assertFalse(result['reconciled'])
        self.assertEqual(result['missing_rejections'], [missing])
        self.assertEqual(result['residual_rejections'], [self.failures[0]])

    def test_wrong_kind_and_extra_failure(self):
        self.failures[0] = self.failures[0].replace(': body ', ': state ')
        self.failures.append('- harness (edge): unexpected failure')
        self.save_report()
        result = self.check()
        self.assertFalse(result['reconciled'])
        self.assertEqual(len(result['residual_rejections']), 2)

    def test_extra_change(self):
        record = recon.strict.load_json(self.edge)
        record['steps'][11]['response']['body']['extra'] = {'stream_url': 'wrong'}
        self.edge.write_text(json.dumps(record))
        self.assertIn('extra stream_url', str(self.check()['errors']))

    def test_missing_change(self):
        record = recon.strict.load_json(self.edge)
        record['steps'][11] = recon.strict.load_json(self.base)['steps'][11]
        self.edge.write_text(json.dumps(record))
        self.refresh(self.edge.parent)
        self.assertIn('missing expected', str(self.check()['errors']))

    def test_other_field_type_change(self):
        record = recon.strict.load_json(self.edge)
        record['steps'][11]['response']['status'] = 200.0
        self.edge.write_text(json.dumps(record))
        with self.assertRaisesRegex(ValueError, 'residual difference'):
            self.check()

    def test_stale_comparison(self):
        record = recon.strict.load_json(self.edge)
        record['steps'][0]['response']['status'] = 500
        self.edge.write_text(json.dumps(record))
        with self.assertRaisesRegex(ValueError, 'comparison.json'):
            self.check()

    def test_wrong_record(self):
        record = recon.strict.load_json(self.edge)
        record['scenario'] = 'reregister'
        self.edge.write_text(json.dumps(record))
        with self.assertRaisesRegex(ValueError, 'identity mismatch'):
            self.check()

    def test_stale_report(self):
        self.report.write_text(self.text.replace('error', 'warning'))
        with self.assertRaisesRegex(ValueError, 'report.md'):
            self.check()


if __name__ == '__main__':
    unittest.main()
