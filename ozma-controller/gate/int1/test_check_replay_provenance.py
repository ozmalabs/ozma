import contextlib
import io
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_replay_provenance as checker


class ReplayProvenanceTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.out = root / 'review'
        self.out.mkdir()
        (self.out / 'report.json').write_text('{}')
        self.replay = root / 'docs/controller-migration/core-replay'
        shutil.copytree(checker.replay.REPLAY_DIR, self.replay)
        self.harness = root / 'tools/controller_migration/core_replay.py'
        self.harness.parent.mkdir(parents=True)
        shutil.copyfile(checker.replay.__file__, self.harness)
        self.saved = self.replay / 'baseline/provenance.json'
        self.inv = checker.replay.capability_map.inventory()
        digest = self.inv['controller_inventory_sha256']
        self.core = Path('capabilities/core/core.json')
        self.map = Path('docs/controller-migration/capability-map.json')
        for folder in (root, self.out / 'candidate', self.out / 'candidate/opt-in'):
            (folder / self.core).parent.mkdir(parents=True)
            (folder / self.map).parent.mkdir(parents=True, exist_ok=True)
            (folder / self.core).write_text(json.dumps({'a3_inventory_sha256': digest}))
            (folder / self.map).write_text(json.dumps({'inventory': self.inv}))
        _, inputs = checker.replay_inputs(root)
        self.data = inputs | checker.generated(root) | self.inv
        self.saved.write_text(json.dumps(self.data))
        self.enterContext(patch.object(checker, 'ROOT', root))
        self.review = self.enterContext(patch.object(checker.media, 'review', return_value={
            'inventory': digest, 'unexpected': []}))

    def run_check(self, code):
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(checker.main([str(self.out)]), code)
        if code == 2:
            self.assertEqual(stdout.getvalue(), '')
            return
        return json.loads(stdout.getvalue())

    def test_aligned_and_informational_core_digest(self):
        self.data['core_json_sha256'] = 'a' * 64
        self.saved.write_text(json.dumps(self.data))
        before = self.saved.read_bytes()
        result = self.run_check(0)
        self.review.assert_called_once_with(self.out)
        self.assertEqual(result['recapture_required'], [])
        self.assertEqual(result['comparisons']['checkout']['informational_differences'], ['core_json_sha256'])
        self.assertEqual(self.saved.read_bytes(), before)

    def test_stale_baseline_inventories(self):
        for key in ('a3_inventory_sha256', 'controller_inventory_sha256'):
            self.data[key] = '0' * 64
        self.saved.write_text(json.dumps(self.data))
        result = self.run_check(1)
        self.assertTrue(result['recapture_required'])
        for row in result['comparisons'].values():
            self.assertEqual(row['strict_mismatches'], ['a3_inventory_sha256', 'controller_inventory_sha256'])

    def test_checkout_and_candidate_are_independent(self):
        (checker.ROOT / self.core).write_text(json.dumps({'a3_inventory_sha256': 'a' * 64}))
        rows = self.run_check(1)['comparisons']
        self.assertEqual(rows['checkout']['strict_mismatches'], ['a3_inventory_sha256'])
        self.assertEqual(rows['default']['strict_mismatches'], [])

    def test_opt_in_core_payload_drift_even_if_review_succeeds(self):
        (self.out / 'candidate/opt-in' / self.core).write_text(json.dumps({'a3_inventory_sha256': 'b' * 64}))
        rows = self.run_check(1)['comparisons']
        self.assertFalse(rows['opt-in']['generated_inputs_aligned'])

    def test_map_alignment_separate_from_strict_keys(self):
        (checker.ROOT / self.map).write_text(json.dumps({'inventory': {'controller_inventory_sha256': 'c' * 64}}))
        row = self.run_check(1)['comparisons']['checkout']
        self.assertEqual(row['strict_mismatches'], [])
        self.assertFalse(row['generated_inputs_aligned'])

    def test_harness_and_shared_wire_drift(self):
        self.harness.write_text('# changed')
        (self.replay / 'scenarios/_node_wire.json').write_text('{}')
        row = self.run_check(1)['comparisons']['default']
        self.assertEqual(row['changed_scenario_files'], ['_node_wire.json'])
        self.assertEqual(row['strict_mismatches'], ['harness_sha256', 'scenario_sha256'])

    def test_missing_duplicate_or_invalid_baseline_key(self):
        del self.data['harness_sha256']
        for text in (json.dumps(self.data), '{"x":1,"x":2}', json.dumps(self.data | {'harness_sha256': None})):
            self.saved.write_text(text)
            self.run_check(2)

    def test_incomplete_records(self):
        (self.replay / 'baseline/01-register-profiles.json').unlink()
        self.run_check(2)

    def test_unverified_or_stale_candidate(self):
        self.review.return_value['unexpected'] = ['drift']
        self.run_check(2)
        self.review.return_value = {'inventory': '0' * 64, 'unexpected': []}
        self.run_check(2)
        self.review.side_effect = ValueError('stale input')
        self.run_check(2)


if __name__ == '__main__':
    unittest.main()
