import subprocess
import unittest
from unittest.mock import patch

from jsonschema import ValidationError

import consumer


class Interop(unittest.TestCase):
    def test_sdk_reports(self):
        fixture = consumer.load(consumer.GOLDEN / 'vacuum-grain-draft.json')
        for index, case in enumerate(fixture['cases']):
            with self.subTest(case=case['name']):
                accepted = {'passId': fixture['intent']['pass']}
                result = consumer.read(accepted, index, authorized=True)
                self.assertEqual(result, {'return': case['expected']['coverage']})

    def test_unknown_pass_is_a_typed_failure(self):
        self.assertEqual(consumer.read({'passId': 'missing'}, 1, authorized=True),
                         {'fail': 'unknown-pass', 'payload': None})

    def test_denied_before_contact(self):
        with patch.object(consumer, 'provider') as call:
            with self.assertRaises(PermissionError):
                consumer.read({'passId': 'pass-1'}, 1)
            call.assert_not_called()

    def test_invalid_input_at_both_ends(self):
        with self.assertRaises(ValidationError):
            consumer.read({'passId': ''}, 1, authorized=True)
        with self.assertRaises(subprocess.CalledProcessError):
            consumer.provider('coverage', '1', value='')

    def test_schema_and_selection_are_separate(self):
        offer = consumer.provider('offer')
        with self.assertRaises(ValidationError):
            consumer.bind(dict(offer, extra=True))
        for key in offer:
            bad = dict(offer, **{key: 'other'})
            if key == 'operation':
                bad[key] = dict(offer[key], revision='draft-3')
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, 'ineligible'):
                consumer.bind(bad)
        del offer['destination']
        with self.assertRaisesRegex(ValueError, 'ineligible'):
            consumer.bind(offer)

    def test_reject_bad_outcomes(self):
        op = consumer.bind(consumer.provider('offer'))
        for result in [{'return': 'accepted'}, {'fail': 'unknown-pass', 'payload': 0},
                       {'fail': 'other', 'payload': None}, {'passId': 'pass-1'},
                       {'return': 'complete', 'fail': 'unknown-pass', 'payload': None}]:
            with self.subTest(result=result), self.assertRaises((ValueError, ValidationError)):
                consumer.check_result(op, result)
