"""Filter subtitle focus diagnostics. Never echo untrusted instrumentation bytes."""
import re
import subprocess
import sys
from pathlib import Path


SAMPLE = rb'[0-9]{1,4},(?:subtitle|fixture_other|outside_or_none|unknown),[01?]{12}'
REPORT = re.compile(rb'INSTRUMENTATION_RESULT: failure=window_timeout focusEvidence=(unavailable|' +
                    SAMPLE + rb'(?:;' + SAMPLE + rb'){0,2})')


def summarize(raw):
    if len(raw) > 4096:
        return 'unavailable'
    lines = raw.replace(b'\r\n', b'\n').removesuffix(b'\n').split(b'\n')
    if len(lines) != 3 or lines[-1] != b'INSTRUMENTATION_CODE: 0':
        return 'unavailable'
    if b'INSTRUMENTATION_RESULT: subtitle=failed' not in lines[:2]:
        return 'unavailable'
    for line in lines[:2]:
        match = REPORT.fullmatch(line)
        if match:
            return match[1].decode('ascii')
    return 'unavailable'


def main():
    # Use the repository's unchanged validator. Never pass a partial prefix as a complete result.
    if sys.argv[1:] == ['--hosted']:
        pkg = 'labs.ozma.libraryfixture'
        cmd = ['timeout', '90s', 'adb', '-s', 'emulator-5554', 'shell', 'am', 'instrument', '-w', '-r',
               '-e', 'focusEvidence', '1', f'{pkg}/{pkg}.SubtitleInstrumentation']
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
            raw = process.stdout.read(4097)
            process.stdout.close()
            status = process.wait()
    else:
        raw = sys.stdin.buffer.read(4097)
        status = 0 if sys.argv[1:] == ['0'] else 1
    if len(raw) > 4096 or status != 0:
        sys.exit('Subtitle producer failed or exceeded its output bound')
    checker = Path(__file__).with_name('check_library_instrumentation.py')
    checked = subprocess.run([sys.executable, '-I', '-B', checker, '--subtitle', '--exit-code', '0'],
                             input=raw, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5)
    if checked.returncode:
        print('focusEvidence=' + summarize(raw))
        sys.exit('Subtitle verification failed')
    # The existing verifier accepted the exact success bundle, including
    # numeric frame evidence. Keep that evidence available for comparisons.
    sys.stdout.buffer.write(raw)


if __name__ == '__main__':
    main()
