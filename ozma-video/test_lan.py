# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import os
import runpy
import unittest
from pathlib import Path

lan = runpy.run_path(str(Path(__file__).with_name("lan.py")))
validate_fault = lan["validate_fault"]


class TimeoutTest(unittest.TestCase):
    def test_partial_reply_stays_private(self):
        reader, writer = os.pipe()
        with (
            os.fdopen(reader, "rb") as stream,
            os.fdopen(writer, "wb", buffering=0) as out,
        ):
            out.write(b"private partial reply")
            with self.assertRaises(lan["FixtureTimeout"]) as raised:
                lan["read_line"](stream, 0.01, "offer-1")
        self.assertEqual(raised.exception.stage, "offer-1")
        self.assertNotIn("private", str(raised.exception))


class RecoveryTest(unittest.TestCase):
    def setUp(self):
        self.sender = {
            "auto_fault": 125,
            "auto_events": [[0, "cpu", True, 1]]
            + [[i, "gpu", i == 5, 1] for i in range(5, 125)]
            + [[125, "cpu", True, 1]],
        }
        self.viewer = {"frames": [[125, 1000, 17, 80, True]], "switches": [[250]]}

    def test_counts_outputs_independently_of_source_sequence(self):
        validate_fault(self.sender, self.viewer)
        del self.sender["auto_events"][2]
        with self.assertRaises(ValueError):
            validate_fault(self.sender, self.viewer)

    def test_requires_same_key_and_later_handoff(self):
        for row, index, invalid in [
            (self.sender["auto_events"][-1], 2, False),
            (self.viewer["frames"][0], 0, 126),
            (self.viewer["frames"][0], 4, False),
            (self.viewer["switches"][0], 0, 125),
        ]:
            old, row[index] = row[index], invalid
            with self.assertRaises(ValueError):
                validate_fault(self.sender, self.viewer)
            row[index] = old
