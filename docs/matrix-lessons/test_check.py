"""Regression checks for dependency scheduling without invoking any builds."""

import contextlib
import io
import unittest
from graphlib import CycleError
from unittest.mock import patch

import check


class SchedulingTests(unittest.TestCase):
    def test_failure_blocks_descendants_only(self):
        visited = []

        def run(key):
            visited.append(key)
            if key == 'A':
                raise RuntimeError('fixture')

        output = io.StringIO()
        with patch.object(check, 'check', run), contextlib.redirect_stdout(output), \
                contextlib.redirect_stderr(output):
            self.assertEqual(check.main(), 1)
        self.assertEqual(set(visited), set('ARUMBSPDI'))
        self.assertLess(visited.index('S'), visited.index('P'))
        self.assertLess(visited.index('P'), visited.index('I'))
        self.assertIn('Q: blocked', output.getvalue())

    def test_cycle_stops_before_any_build(self):
        graph = check.dependencies()
        graph['A'].add('F')
        with patch.object(check, 'dependencies', return_value=graph), \
                patch.object(check, 'check') as run, self.assertRaises(CycleError):
            check.main()
        run.assert_not_called()
