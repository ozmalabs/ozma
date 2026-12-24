"""Owned Xvfb-only control: graphical Rust input drives a JS list, then hands back."""

import ctypes as c
import json
import os
import select
import subprocess
import sys

from composition_check import HERE, ROWS
from playwright.sync_api import sync_playwright


def read(proc):
    if not select.select([proc.stdout], [], [], 5)[0]:
        raise RuntimeError('pager response timeout')
    return json.loads(proc.stdout.readline())


def main():
    if not os.environ.get('OZMA_PRIVATE_XVFB'):
        # Use a private server; keyboard input must not go to the user's desktop.
        subprocess.run(['xvfb-run', '-a', sys.executable, __file__], check=True,
                       env={**os.environ, 'OZMA_PRIVATE_XVFB': '1'})
        return
    x = c.CDLL('libX11.so.6')
    xt = c.CDLL('libXtst.so.6')
    x.XOpenDisplay.restype = c.c_void_p
    display = c.c_void_p(x.XOpenDisplay(None))
    if not display.value:
        raise RuntimeError('no X display')
    with sync_playwright() as pw:
        browser = pw.firefox.launch()
        page = browser.new_page()
        page.set_content('<ul></ul><main></main>')
        for script in ('message-list', 'window-state'):
            page.add_script_tag(path=str(HERE / f'components/{script}.js'))
        page.evaluate('''rows => {
            const list = OzmaMessageList.create(document.querySelector('ul'));
            const state = OzmaWindowState.create(rows, 2);
            window.calls = [];
            window.show = n => {list.render(state.select(n), false);calls.push(n);};
            show(1);
        }''', ROWS)
        proc = subprocess.Popen([HERE / 'view/target/release/pager', '--graphical', '--total', '5'],
                                stdout=subprocess.PIPE)
        try:
            if read(proc)['page'] != 1:
                raise AssertionError('initial page')
            tree = subprocess.check_output(['xwininfo', '-root', '-tree'], text=True)
            window, = [int(line.split()[0], 16) for line in tree.splitlines() if '"Ozma Pager"' in line]
            x.XSetInputFocus(display, c.c_ulong(window), 2, 0)
            for key, expected in [('n', 2), ('n', 3), ('p', 2), ('d', None)]:
                code = x.XKeysymToKeycode(display, ord(key))
                for pressed in (1, 0):
                    xt.XTestFakeKeyEvent(display, code, pressed, 0)
                x.XSync(display, 0)
                frame = read(proc)
                if expected is None:
                    if frame != {'mode': 'engine'}:
                        raise AssertionError(frame)
                    break
                if frame['callback'] != expected or frame['page'] != expected:
                    raise AssertionError(frame)
                page.evaluate('n => window.show(n)', frame['callback'])
                last = frame
            if proc.wait(timeout=5):
                raise AssertionError('native did not exit normally')
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            x.XCloseDisplay(display)
        if page.evaluate('typeof window.OzmaPager') != 'undefined':
            raise AssertionError('browser pager loaded too early')
        page.add_script_tag(path=str(HERE / 'components/pager.js'))
        page.evaluate('''s => OzmaPager.create(document.querySelector('main'), show).render(s.page,s.total)''', last)
        if page.evaluate('window.calls') != [1, 2, 3, 2]:
            raise AssertionError('unexpected callback on restore')
        page.get_by_role('button', name='Next').press('Enter')
        calls = page.evaluate('window.calls')
        ids = page.locator('li').evaluate_all('rows => rows.map(row=>+row.dataset.id)')
        if calls != [1, 2, 3, 2, 3] or ids != [5, 6]:
            raise AssertionError((calls, ids))
        print(json.dumps({'browser': browser.version, 'pages': calls, 'final_rows': ids,
                          'pager_js_deferred': True, 'restore_callbacks': 0}, indent=2))
        browser.close()


if __name__ == '__main__':
    main()
