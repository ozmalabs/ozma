import unittest
from pathlib import Path
from runpy import run_path

module = run_path(str(Path(__file__).resolve().parents[2] / 'scripts/filter_focus.py'))
summarize = module['summarize']
focus_hint = module['focus_hint']


class SanitizationTest(unittest.TestCase):
    def test_window_categories(self):
        self.assertEqual(focus_hint(b'  mCurrentFocus=null\r\n'), 'none')
        for label, category in [(b'NotificationShade', 'system_bar_or_shade'),
                                (b'com.android.systemui/.Dialog', 'system_ui'),
                                (b'labs.ozma.libraryfixture/.SubtitleActivity', 'fixture'),
                                (b'private.app/.Private', 'other_component'),
                                (b'private title', 'unknown')]:
            self.assertEqual(focus_hint(b' mCurrentFocus=Window{ace1 u0 ' + label + b'}\n'), category)

    def test_ambiguous_window_is_unknown(self):
        for raw in [b'', b'mCurrentFocus=null\nmCurrentFocus=null', b'mCurrentFocus=null' + b' ' * 513,
                    b'mCurrentFocus=Window{ace1 u0 NotificationShade\x1b}', b'mCurrentFocus=null extra']:
            self.assertEqual(focus_hint(raw), 'unknown')

    sample = b'751,outside_or_none,001111111010'
    error = b'INSTRUMENTATION_RESULT: failure=window_timeout focusEvidence='
    failed = b'INSTRUMENTATION_RESULT: subtitle=failed'
    code = b'INSTRUMENTATION_CODE: 0'

    def test_allowlisted_only(self):
        for value in [self.sample, self.sample + b';3005,unknown,????111110??;6020,fixture_other,111111111001']:
            raw = b'\r\n'.join([self.failed, self.error + value, self.code])
            self.assertEqual(value.decode(), summarize(raw))

    def test_untrusted_data_never_echoed(self):
        for value in [b'private title', self.sample + b'\nsecret', self.sample + b'\x1b[0m',
                      self.sample.replace(b'outside_or_none', b'com.example.private'),
                      self.sample + b'1', b';'.join([self.sample] * 4), b'x' * 5000, b'\xff']:
            self.assertEqual('unavailable', summarize(b'\n'.join([self.error + value, self.failed, self.code])))

    def test_incomplete_or_conflicting_result(self):
        raw = b'\n'.join([self.error + self.sample, self.failed, self.code])
        for value in [b'', raw + b'\nextra', raw.replace(b'CODE: 0', b'CODE: -1'), raw.replace(b'failed', b'passed')]:
            self.assertEqual('unavailable', summarize(value))
