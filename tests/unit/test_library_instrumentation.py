"""Synthetic command output only. No Android SDK, device or runner required."""

from pathlib import Path
import subprocess
import sys
import unittest


CHECK = Path(__file__).resolve().parents[2] / "scripts/check_library_instrumentation.py"
PHONE = b"INSTRUMENTATION_RESULT: 360dp=passed\n"
WIDE = b"INSTRUMENTATION_RESULT: 840dp=passed\n"
OK = b"INSTRUMENTATION_CODE: -1\n"
COMPLETE = PHONE + WIDE + OK


class LibraryInstrumentationTest(unittest.TestCase):
    def check(self, output, status=0, expected=1):
        args = [] if status is None else ["--exit-code", str(status)]
        result = subprocess.run(
            [sys.executable, "-I", "-B", str(CHECK), *args],
            input=output, capture_output=True, timeout=5,
        )
        self.assertEqual(result.returncode, expected, result.stderr)
        if expected:
            self.assertEqual(result.stdout, b"")
            self.assertTrue(result.stderr)
        else:
            self.assertIn(b"360dp and 840dp passed", result.stdout)
            self.assertEqual(result.stderr, b"")

    def test_success_in_either_bundle_order(self):
        for output in (COMPLETE, WIDE + PHONE + OK, COMPLETE.rstrip(b"\n"),
                       b"\r\n" + COMPLETE.replace(b"\n", b"\r\n")):
            with self.subTest(output=output):
                self.check(output, expected=0)

    def test_producer_status_required_even_with_complete_output(self):
        for status in (1, 124, 137, 143, -9, 255):
            with self.subTest(status=status):
                self.check(COMPLETE, status=status)
        self.check(COMPLETE, status=None, expected=2)
        self.check(COMPLETE, status="unknown", expected=2)

    def test_incomplete_or_mixed_runs(self):
        for output in (b"", OK, PHONE, WIDE, PHONE + OK, WIDE + OK, PHONE + WIDE,
                       PHONE + WIDE + OK[:-2], PHONE + WIDE[:-4] + OK,
                       PHONE + OK + WIDE, PHONE + PHONE + WIDE + OK,
                       COMPLETE + OK, COMPLETE + COMPLETE, PHONE + OK + WIDE + OK):
            with self.subTest(output=output):
                self.check(output)

    def test_crash_timeout_and_failure_are_fatal(self):
        for failure in (
            b"INSTRUMENTATION_RESULT: shortMsg=Process crashed.\n",
            b"INSTRUMENTATION_FAILED: fixture\n",
            b"INSTRUMENTATION_ABORTED: fixture\n",
            b"INSTRUMENTATION_STATUS_CODE: -2\n",
            b"adb: device offline\n", b"Timeout waiting for instrumentation\n",
            b"INSTRUMENTATION_RESULT: 840dp=java.lang.IllegalStateException\n\tat fixture\n",
        ):
            with self.subTest(failure=failure):
                self.check(failure + COMPLETE)
                self.check(COMPLETE + failure)
                self.check(PHONE + failure + OK)

    def test_exact_values_and_finish_code(self):
        for bad in (b"0", b"1", b"-10", b"-1 extra", b"-1\x00", b""):
            with self.subTest(code=bad):
                self.check(PHONE + WIDE + b"INSTRUMENTATION_CODE: " + bad + b"\n")
        for bad in (b"passed!", b"Passed", b"pass", b"failed", b"passed\rerror",
                    b"passed\xff", b"passed=passed", b"passed "):
            with self.subTest(value=bad):
                self.check(PHONE.replace(b"passed", bad) + WIDE + OK)
        self.check(PHONE.replace(b"360dp", b"1360dp") + WIDE + OK)
        self.check(PHONE.replace(b"RESULT", b"STATUS") + WIDE + OK)
        self.check(b"echo " + COMPLETE)
        self.check(PHONE + WIDE + b"INSTRUMENTATION_STATUS_CODE: -1\n")
        self.check(PHONE + WIDE.replace(b"passed", b"failed") + b"INSTRUMENTATION_CODE: 0\n")


if __name__ == "__main__":
    unittest.main()
