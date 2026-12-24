import unittest

from fixture import _history_payload, _events_payload
from observe import dependencies
from projection import infer, project


class Projection(unittest.TestCase):
    def test_swapped_sources(self):
        rows = _history_payload('a', '')['rows']
        rendered = [dict(r, author=r['text'], text=r['author']) for r in rows]
        mapping = infer(rows, rendered)
        self.assertEqual(mapping['text'], 'author')
        self.assertEqual(project(mapping, dict(rows[0], author='Lin'))['text'], 'Lin')

    def test_identical_columns_abstain(self):
        rows = [dict(r, author=r['text']) for r in _history_payload('a', '')['rows']]
        with self.assertRaises(ValueError):
            infer(rows, rows)


class Dependencies(unittest.TestCase):
    def setUp(self):
        self.open = ('open', '/history?channel=a', _history_payload('a', ''))
        self.older = ('older', '/history?channel=a&cursor=older', _history_payload('a', 'older'))
        self.events = ('events', '/events?channel=a&after=0', _events_payload('a', 0))

    def test_independent_sequence(self):
        bindings = dependencies([self.open, self.events,
                                 ('events', '/events?channel=a&after=3', _events_payload('a', 3))])
        self.assertEqual([op.get('after') for op in bindings], [None, '0.seq', '1.seq'])

    def test_wrong_producer(self):
        for trace in ([self.older], [self.open, self.older, self.older],
                      [self.open, self.events, self.events],
                      [self.open, ('older', '/history?channel=b&cursor=older', _history_payload('b', 'older'))],
                      [self.open, ('older', '/history?channel=a&cursor=expired', self.older[2])]):
            with self.subTest(trace=trace), self.assertRaises(ValueError):
                dependencies(trace)
