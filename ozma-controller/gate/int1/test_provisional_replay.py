import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import provisional_replay as replay


class ProvisionalReplayTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.original = replay.audit.ROOT / replay.BASE
        self.fresh = self.root / 'fresh'
        shutil.copytree(self.original, self.fresh)

    def test_identical(self):
        self.assertEqual(replay.drift(self.original, self.fresh), {
            'provisional': True, 'changed_records': {}, 'strict_mismatches': [], 'provenance_changes': {}})

    def test_informational_and_strict(self):
        path = self.fresh / 'provenance.json'
        data = replay.load(path)
        data.update(controller_files=379, controller_inventory_sha256='0' * 64)
        replay.save(path, data)
        diff = replay.drift(self.original, self.fresh)
        self.assertEqual(diff['strict_mismatches'], ['controller_inventory_sha256'])
        self.assertEqual(diff['provenance_changes']['controller_files'], [369, 379])

    def test_missing_record(self):
        (self.fresh / '14-status-events.json').unlink()
        with self.assertRaisesRegex(ValueError, 'different record sets'):
            replay.drift(self.original, self.fresh)

    def test_refuse_checkout_symlink(self):
        (self.root / 'repo').symlink_to(replay.audit.ROOT)
        evidence = {'comparisons': {'default': {'generated_inputs_aligned': True}}}
        with patch.object(replay.audit, 'check', return_value=evidence):
            with self.assertRaisesRegex(ValueError, 'private clone'):
                replay.capture(self.root, self.root)

    def test_raw_and_semantic_drift(self):
        path = self.fresh / '14-status-events.json'
        data = replay.load(path)
        data['steps'][2]['response']['close_code'] = None
        data['steps'][3]['response']['accepted'] = True
        replay.save(path, data)
        diff = replay.drift(self.original, self.fresh)['changed_records'][path.name]
        self.assertEqual(diff['changed_steps'], [3, 4])
        self.assertEqual([d['kind'] for d in diff['comparison']], ['ws'])

    def test_unaligned_never_runs_harness(self):
        evidence = {'comparisons': {'default': {'generated_inputs_aligned': False}}}
        with patch.object(replay.audit, 'check', return_value=evidence), patch.object(replay.subprocess, 'run') as run:
            with self.assertRaisesRegex(ValueError, 'unaligned'):
                replay.capture(self.root, self.root)
            run.assert_not_called()

    def test_failed_judge_survives_passing_synthetic(self):
        self.enterContext(patch.object(replay, 'summarize_gate', return_value={}))
        (self.root / 'core-all-test/gate').mkdir(parents=True)
        (self.root / 'core-all-test/gate/report.md').touch()
        with patch.dict(replay.os.environ, OZMA_GATE_SDK='sdk'), patch.object(
                replay.subprocess, 'run', side_effect=[replay.subprocess.CompletedProcess([], rc) for rc in (1, 0, 0)]) as run:
            self.assertEqual(replay.integrated(self.root), 1)
        self.assertIn('--unshare-net', run.call_args_list[1].args[0])
        self.assertEqual(run.call_args.args[0][2].name, 'reconcile_proxy.py')
        self.assertEqual(run.call_args.args[0][-1], self.root / 'core-all-test/gate')
        self.assertTrue((self.root / 'proxy-reconciliation.json').exists())
        self.assertEqual(json.loads((self.root / 'integrated.json').read_text()),
                         {'provisional': True, 'runner_exit': 1, 'synthetic_exit': 0})

    def test_incomplete_target_rejected(self):
        (self.root / 'direct').mkdir()
        replay.save(self.root / 'direct/comparison.json', {})
        with self.assertRaisesRegex(ValueError, 'incomplete direct comparison'):
            replay.summarize_gate(self.root, self.fresh)
