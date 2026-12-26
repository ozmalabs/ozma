"""Run only under an isolated Xvfb display; no physical device interaction."""
import ctypes as c
import os
from pathlib import Path
import subprocess
import time


def main():
    if not os.environ.get('XAUTHORITY', '').startswith(('/tmp/xvfb-run.', '/tmp/opencode/xvfb-run.')):
        raise SystemExit('Use xvfb-run -a -s "-screen 0 1280x720x24" python3 check_window.py')
    x = c.CDLL('libX11.so.6')
    test = c.CDLL('libXtst.so.6')
    x.XOpenDisplay.restype = c.c_void_p
    display = c.c_void_p(x.XOpenDisplay(None))
    assert display.value
    app = subprocess.Popen([Path('target/debug/ozma-appliance-native'), '--demo'])

    def key(keysym):
        code = x.XKeysymToKeycode(display, keysym)
        for state in (1, 0):
            assert test.XTestFakeKeyEvent(display, code, state, c.c_ulong(0))
            x.XSync(display, False)
            time.sleep(.12)

    def check(label):
        image = subprocess.check_output(['import', '-window', 'root', 'png:-'])
        text = subprocess.check_output(['tesseract', 'stdin', 'stdout', '--psm', '6'], input=image).decode()
        assert label in text, text
        print(label)

    try:
        time.sleep(.6)
        check('Ready')
        key(0xff0d)
        check('Running')
        key(0xff53)
        key(0xff0d)
        check('Cancelled')
        key(0xff1b)
        assert app.wait(timeout=3) == 0
    finally:
        if app.poll() is None:
            app.terminate()
            app.wait(timeout=3)


if __name__ == '__main__':
    main()
