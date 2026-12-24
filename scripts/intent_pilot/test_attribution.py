import unittest

from heldout import attribute, HEARTBEAT, PATHS


class Attribution(unittest.TestCase):
    def test_cache_and_heartbeat(self):
        self.assertEqual(attribute([]), [])
        self.assertEqual(attribute([HEARTBEAT]), [])
        for path in PATHS[:-1]:
            for traffic in ([HEARTBEAT, path], [path, HEARTBEAT]):
                self.assertEqual(attribute(traffic), [path])

    def test_ambiguity(self):
        for traffic in ([PATHS[0], PATHS[0]], PATHS[:2], ['/unknown'],
                        [PATHS[0], '/unknown'], ['/fixture-heartbeat?extra=1']):
            with self.subTest(traffic=traffic):
                self.assertIsNone(attribute(traffic))
