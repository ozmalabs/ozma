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


def focus_hint(raw):
    # Window labels are hints, not authoritative process identities.
    lines = raw.splitlines()
    if len(raw) > 512 or len(lines) != 1:
        return 'unknown'
    line = lines[0].strip()
    if line == b'mCurrentFocus=null':
        return 'none'
    match = re.fullmatch(rb'mCurrentFocus=Window\{[0-9a-f]+ u0 ([ -~]+)\}', line)
    if not match:
        return 'unknown'
    label = match[1]
    if label in (b'NotificationShade', b'StatusBar', b'NavigationBar'):
        return 'system_bar_or_shade'
    component = re.fullmatch(rb'([a-zA-Z0-9_.]+)/[a-zA-Z0-9_.$]+', label)
    if not component:
        return 'unknown'
    return {b'labs.ozma.libraryfixture': 'fixture',
            b'com.android.systemui': 'system_ui'}.get(component[1], 'other_component')


def sample_window():
    # Filter on the disposable emulator; never print or persist the label.
    try:
        result = subprocess.run(['adb', '-s', 'emulator-5554', 'shell',
                                 "dumpsys window displays | grep '^[[:space:]]*mCurrentFocus=' | head -c 513"],
                                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=1.5)
        return focus_hint(result.stdout) if result.returncode == 0 else 'unknown'
    except (OSError, subprocess.TimeoutExpired):
        return 'unknown'


def main():
    hint = 'unavailable'
    # Use the repository's unchanged validator. Never pass a partial prefix as a complete result.
    if sys.argv[1:] == ['--hosted']:
        pkg = 'labs.ozma.libraryfixture'
        cmd = ['timeout', '90s', 'adb', '-s', 'emulator-5554', 'shell', 'am', 'instrument', '-w', '-r',
               '-e', 'focusEvidence', '1', f'{pkg}/{pkg}.SubtitleInstrumentation']
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
            # One snapshot during a slow run, before instrumentation teardown.
            # Startup time varies; this is not synchronized with the local samples.
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                observed = sample_window()
                if process.poll() is None:
                    hint = observed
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
        samples = summarize(raw)
        print('focusEvidence=' + samples)
        if 'outside_or_none' in samples:
            print('windowLabelHint=' + hint)
        sys.exit('Subtitle verification failed')
    # The existing verifier accepted the exact success bundle, including
    # numeric frame evidence. Keep that evidence available for comparisons.
    sys.stdout.buffer.write(raw)


if __name__ == '__main__':
    main()
