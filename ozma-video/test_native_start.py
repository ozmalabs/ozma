"""Sequence and encoder attribution for the disposable native fixture."""
import unittest
from contextlib import redirect_stdout
from io import StringIO

from native_start import join_stages
from phase_report import report
from churn import capture_stages, decisions, parse
import motion


class Motion(unittest.TestCase):
    def test_admission_loss_and_marker_accounting(self):
        lines = ['motion_start=10', 'motion_cpu=14', 'admitted_fps=60', 'ffmpeg_avc=1', 'ffmpeg_avc=1']
        for seq, marker in [(1,0),(2,0),(4,17),(5,1920),(6,34)]:
            lines.append(f'tick_us={seq*100} read_seq={seq}')
            for i in range(2):
                lines.append(f'motion_view={i} motion_seq={seq} motion_tick={seq*100+30} marker={marker}')
        text = '\n'.join(lines)
        rows = list(motion.parse(text, 5, False, 60))
        for row in rows:
            self.assertEqual((row['pictures'], row['marker_changes'], row['absent_markers'],
                              row['missing_sequences'], row['age_p99_us']), (5,1,1,1,30))
        for bad in (text.replace('fps=60','fps=30'),text.replace('motion_seq=4','motion_seq=2')):
            with self.assertRaises(ValueError):
                list(motion.parse(bad,5,False,60))


class Churn(unittest.TestCase):
    def test_capture_stall_attribution(self):
        trace = ('tick_us=0 read_seq=1\ntick_us=7 worker_seq=1\n'
                 'tick_us=100009 packed_seq=1\ntick_us=100020 raw_seq=1\n'
                 'tick_us=100033 read_seq=2')
        stats = capture_stages(trace)
        self.assertEqual([stats[k] for k in ('queue_max','capture_max','resume_max','next_max','stalls')],
                         [7,100002,11,13,1])
        with self.assertRaises(ValueError):
            capture_stages(trace.replace('100009','100021'))

    def test_decision_accounting(self):
        zero = 'join_decision=Surface\n'*20
        self.assertEqual(decisions(zero, 'zero', {'extra': 0, 'held': 0})['Surface'], 20)
        with self.assertRaises(ValueError):
            decisions(zero, 'zero', {'extra': 0, 'held': 1})
        with self.assertRaises(ValueError):
            decisions(zero, 'zero', {'extra': 1})
        trace = 'join_decision=Allow\njoin_decision=Spacing\n'*10
        self.assertEqual(decisions(trace, 'budget', {'extra': 7})['Spacing'], 10)
        with self.assertRaises(ValueError):
            decisions(trace, 'budget', {'extra': 11})

    def test_churn_requires_freshness_and_incumbent_isolation(self):
        lines = ['churn_start=0'] + ['ffmpeg_avc=1 parallel_start=1'] * 21
        for i in range(20):
            t = 100 * i
            lines += [f'join_min={2*i}', f'tick_us={t+1} read_seq={2*i}',
                      f'extra_seq={2*i}', f'tick_us={t+5} read_seq={2*i+1}',
                      f'incumbent_seq={2*i+1} decoded_tick={t+10} luma={16 if i%2 else 235}',
                      f'churn_join={i} request_tick={t} join_us=20 first_seq={2*i}']
        lines.append('churn_end=2000 cpu_us=10 peak_kib=12')
        text = '\n'.join(lines)
        row = parse(text, True)
        self.assertEqual((row['used'], row['gap_p95'], row['age_p95']), (20, 100, 5))
        for old, bad in [('join_min=0', 'join_min=1'), ('extra_seq=0', 'extra_seq=1'), ('luma=235', 'luma=16')]:
            with self.assertRaises(ValueError):
                parse(text.replace(old, bad, 1), True)


class JoinStages(unittest.TestCase):
    trace = '''tick_us=10 read_seq=2
tick_us=30 read_seq=3
tick_us=32 join_min=4 join_encoder=8
tick_us=50 read_seq=4
tick_us=70 read_seq=5
tick_us=75 raw_seq=5
tick_us=80 key_seq=5 key_encoder=3
tick_us=85 key_seq=5 key_encoder=8'''
    values = dict(join_tick_us=25, join_sequence=5, join_assembled_us=65, join_decoded_us=80)

    def test_crossed_fence_and_skipped_slot(self):
        self.assertEqual(join_stages(self.trace, self.values), dict(
            join_min=4, skipped=1, crossed_reads=1, read_phase_us=15,
            wait_read_us=25, skip_us=20, read_us=5, raw_to_key_us=10,
            delivery_us=5, decode_us=15))

    def test_reject_stale_ambiguous_or_incomplete_traces(self):
        for trace in (self.trace.replace('join_min=4', 'join_min=6'),
                      self.trace.replace('key_encoder=3', 'key_encoder=8'),
                      self.trace.replace('key_encoder=8', 'key_encoder=7'),
                      self.trace.replace('tick_us=85', 'tick_us=95')):
            with self.assertRaises(ValueError):
                join_stages(trace, self.values)

    def test_report_enforces_complete_timing_partition(self):
        row = dict(self.values, mode='matching', status='ok', attempt=0, x11_fallback=0,
                   **join_stages(self.trace, self.values))
        with redirect_stdout(StringIO()) as output:
            report([row])
            self.assertIn('post_wait_us median 55', output.getvalue())
            self.assertIn('post_read_us median 30', output.getvalue())
            with self.assertRaises(ValueError):
                report([dict(row, join_decoded_us=81)])
            with self.assertRaises(SystemExit):
                report([row, dict(row, status='failed')])
