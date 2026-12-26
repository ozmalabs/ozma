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
    def test_decoded_pcm(self):
        result = b'INSTRUMENTATION_RESULT: pcm=passed\n'
        evidence = (b'INSTRUMENTATION_RESULT: evidence=rate=48000;channels=1;skip=4800;samples=24000;'
                    b'eng=3,s16,31,29,440,88,999,0;fra=1,f32,32,29,878,89,0,998;release=ok\n')
        valid = result + evidence + OK

        def run(data, status=0):
            return subprocess.run([sys.executable, '-I', '-B', str(CHECK), '--pcm',
                                   '--exit-code', str(status)], input=data, capture_output=True, timeout=5).returncode

        self.assertEqual(run(valid), 0)
        self.assertEqual(run(evidence + result + OK), 0)
        self.assertNotEqual(run(valid, 124), 0)
        for bad in (COMPLETE, result + OK, evidence + OK, result + valid, valid + OK,
                    valid.replace(b'fra=1', b'fra=3'), valid.replace(b'440', b'445'),
                    valid.replace(b'878', b'440'), valid.replace(b'999,0', b'899,0'),
                    valid.replace(b'0,998', b'11,998'), valid.replace(b',88,', b',0,'),
                    valid.replace(b'f32', b'u8'), valid.replace(b',31,', b',97,'),
                    valid.replace(b'24000', b'23999'), valid.replace(b'release=ok', b'release=failed')):
            with self.subTest(data=bad):
                self.assertNotEqual(run(bad), 0)

    def test_lifecycle_recreation(self):
        result = b'INSTRUMENTATION_RESULT: lifecycle=passed\n'
        evidence = (b'INSTRUMENTATION_RESULT: evidence=before=600,6,249,2,4;pause=650,650,706;'
                    b'return=900,9,248,2,4;restore=940,940,900,920;resumed=1120,2,247,0,3;'
                    b'green=6300,50,0,255,8;blue=8400,71,1,3,244;stop=ok;release=ok\n')
        valid = result + evidence + OK

        def run(data, status=0):
            return subprocess.run([sys.executable, '-I', '-B', str(CHECK), '--lifecycle',
                                   '--exit-code', str(status)], input=data, capture_output=True, timeout=5).returncode

        self.assertEqual(run(valid), 0)
        self.assertEqual(run(evidence + result + OK), 0)
        self.assertNotEqual(run(valid, 124), 0)
        for bad in (COMPLETE, result + OK, evidence + OK, result + valid, valid + OK,
                    valid.replace(b'650,650', b'650,771'), valid.replace(b'706', b'599'),
                    valid.replace(b'940,940', b'940,941'), valid.replace(b'900,920', b'300,920'),
                    valid.replace(b'1120', b'980'), valid.replace(b'71,1', b'50,1'),
                    valid.replace(b'247,0', b'0,247'), valid.replace(b'release=ok', b'release=failed')):
            with self.subTest(data=bad):
                self.assertNotEqual(run(bad), 0)

    def test_subtitle_rendering_and_disable(self):
        result = b'INSTRUMENTATION_RESULT: subtitle=passed\n'
        evidence = (b'INSTRUMENTATION_RESULT: evidence=track=2;first=1400,240,60,R;second=4500,660,170,G;'
                    b'clear=4700,0,0,G;disabled=9300,0,0,B;stop=ok;release=ok\n')
        valid = result + evidence + OK

        def run(data, status=0):
            return subprocess.run([sys.executable, '-I', '-B', str(CHECK), '--subtitle',
                                   '--exit-code', str(status)], input=data, capture_output=True, timeout=5).returncode

        self.assertEqual(run(valid), 0)
        self.assertEqual(run(evidence + result + OK), 0)
        self.assertNotEqual(run(valid, 124), 0)
        for bad in (COMPLETE, result + OK, evidence + OK, valid + OK, result + valid,
                    valid.replace(b'track=2', b'track=-1'), valid.replace(b'240', b'39'),
                    valid.replace(b'170', b'90'), valid.replace(b'4700', b'4699'),
                    valid.replace(b'4700', b'7500'), valid.replace(b'0,0,G', b'1,0,G'),
                    valid.replace(b'0,0,B', b'0,1,B'), valid.replace(b'9300', b'8999'),
                    valid.replace(b',R;', b',G;'), valid.replace(b'release=ok', b'release=failed')):
            with self.subTest(data=bad):
                self.assertNotEqual(run(bad), 0)

    def test_audio_selection_and_seek(self):
        audio = b'INSTRUMENTATION_RESULT: audio=passed\n'
        evidence = (b'INSTRUMENTATION_RESULT: evidence=duration=12000;eng=3;fra=1;default=3,30,360;'
                    b'switch=1,410,720;seek=1,6010,6320;back=3,6370,6700;stop=ok;release=ok\n')
        valid = audio + evidence + OK
        def run(data, status=0):
            return subprocess.run([sys.executable, '-I', '-B', str(CHECK), '--audio',
                                   '--exit-code', str(status)], input=data, capture_output=True, timeout=5).returncode
        self.assertEqual(run(valid), 0)
        self.assertEqual(run(evidence + audio + OK), 0)
        self.assertNotEqual(run(valid, 124), 0)
        for bad in (COMPLETE, audio + OK, evidence + OK, valid + OK, audio + valid,
                    valid.replace(b'fra=1', b'fra=3'), valid.replace(b'seek=1', b'seek=3'),
                    valid.replace(b'6010', b'2000'), valid.replace(b'6700', b'6400'),
                    valid.replace(b'back=3', b'back=1'), valid.replace(b'stop=ok', b'stop=failed')):
            with self.subTest(data=bad):
                self.assertNotEqual(run(bad), 0)

    def test_video_evidence(self):
        video = b'INSTRUMENTATION_RESULT: video=passed\n'
        evidence = (b'INSTRUMENTATION_RESULT: evidence=duration=12000;red=600,6,245,8,6;'
                    b'pause=620,621,703;seek=6000;green=6300,10,4,126,6;'
                    b'blue=8400,31,6,4,242;stop=ok;release=ok\n')
        valid = video + evidence + OK
        def run(data, code=0):
            return subprocess.run([sys.executable, '-I', '-B', str(CHECK), '--video',
                                   '--exit-code', str(code)], input=data, capture_output=True, timeout=5).returncode
        self.assertEqual(run(valid), 0)
        self.assertEqual(run(evidence + video + OK), 0)
        self.assertNotEqual(run(valid, 124), 0)
        for bad in (COMPLETE, video + OK, evidence + OK, video + valid, valid + OK,
                    valid.replace(b'621', b'855'), valid.replace(b'6000', b'0'),
                    valid.replace(b'126', b'20'), valid.replace(b'31,', b'10,'),
                    valid.replace(b'release=ok', b'release=failed')):
            with self.subTest(data=bad):
                self.assertNotEqual(run(bad), 0)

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
