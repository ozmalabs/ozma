"""Keyboard-only SetupViewer regression with an in-memory recording client.

Run with python3 -B tests/setup_viewer_keyboard.py from controller/ui.
All browser requests are fulfilled from memory; no server or grants.
"""
import os
import subprocess
import unittest
from pathlib import Path

from playwright.sync_api import sync_playwright


ROOT = Path(__file__).resolve().parents[1]
ORIGIN = 'http://127.0.0.1:7399'
APP = '''
import {createRoot} from 'react-dom/client'
import SetupViewer from './src/pages/SetupViewer'
const root = createRoot(document.querySelector('main'))
const offer = {}
window.events = []
window.renderViewer = (control) => root.render(<>
  <button onClick={() => events.push('end')}>End session</button>
  <button>Review replacement plan</button>
  <SetupViewer offer={offer} certificate="fixture" control={control}
    onFailure={() => events.push('failed')} />
  <button>Next</button>
</>)
renderViewer(true)
'''
CLIENT = '''
export default async function init() {}
export function jsCodeToHid(code) {
  return {Tab:43, Escape:41, ShiftLeft:225, F8:65, KeyA:4, Enter:40, ControlLeft:224,
          AltLeft:226, Backslash:49, Space:44, NumpadEnter:88, ShiftRight:229, MetaLeft:227}[code]
}
export const OzmaClient = {connect: async () => ({
  set_listener() {}, stats: () => ({videoFrames:1}),
  send_key: (...args) => events.push(args),
  release_all: () => events.push('release'), close: () => events.push('close')
})}
'''


class ViewerKeyboard(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bundle = subprocess.check_output([
            'node_modules/.bin/esbuild', '--bundle', '--loader=tsx', '--format=esm', '--jsx=automatic',
        ], input=APP, text=True, cwd=ROOT)
        pw = sync_playwright().start()
        cls.addClassCleanup(pw.stop)
        cls.browser = pw.chromium.launch(headless=True, executable_path=os.getenv('C4_CHROMIUM'))
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        page = self.page = self.browser.new_page(service_workers='block')
        self.addCleanup(page.close)
        page.set_default_timeout(4000)
        self.errors = []
        page.on('pageerror', lambda exc: self.errors.append(str(exc)))
        resources = {
            ORIGIN+'/': ('text/html', '<main></main><script type="module" src="/viewer.js"></script>'),
            ORIGIN+'/viewer.js': ('text/javascript', self.bundle),
            ORIGIN+'/ui/setup-client/ozma_web.js': ('text/javascript', CLIENT),
        }

        def serve(route):
            item = resources.get(route.request.url)
            if not item:
                self.errors.append('unexpected request')
                return route.abort()
            route.fulfill(content_type=item[0], body=item[1])

        page.route('**/*', serve)
        page.goto(ORIGIN+'/')
        page.get_by_text('First picture drawn on this canvas.').wait_for()
        self.keys = page.keyboard
        self.canvas = page.locator('canvas')
        self.assertEqual(self.log(), [])

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def log(self):
        return self.page.evaluate('events.slice()')

    def enter_canvas(self):
        for _ in range(3):
            self.keys.press('Tab')
        self.assertTrue(self.canvas.evaluate('c => c === document.activeElement'))
        return self.page.evaluate('events.splice(0)')

    def test_navigation_releases_are_local(self):
        self.assertEqual(self.enter_canvas(), [])
        self.page.get_by_role('button',name='Send F8 to remote computer').focus()
        self.page.evaluate('events.length = 0')
        self.keys.press('Shift+Tab')
        self.assertTrue(self.canvas.evaluate('c => c === document.activeElement'))
        self.assertEqual(self.log(), [])

    def test_remote_keys_remain_remote(self):
        self.enter_canvas()
        for key in ('Tab', 'Shift+Tab', 'Escape'):
            self.keys.press(key)
            self.assertTrue(self.canvas.evaluate('c => c === document.activeElement'))
        self.assertEqual(self.log(), [[43,True,0],[43,False,0],[225,True,2],
                                      [43,True,2],[43,False,2],[225,False,0],
                                      [41,True,0],[41,False,0]])

    def test_modified_f8_keeps_its_release_when_shift_lifts_first(self):
        self.enter_canvas()
        self.keys.down('Shift')
        self.keys.down('F8')
        self.keys.up('Shift')
        self.keys.up('F8')
        self.assertEqual(self.log(), [[225,True,2],[65,True,2],[225,False,0],[65,False,0]])

    def test_held_navigation_key_cannot_repeat_into_remote(self):
        self.keys.press('Tab')
        self.keys.press('Tab')
        self.keys.down('Tab')
        self.keys.down('Tab')
        self.keys.up('Tab')
        self.assertTrue(self.canvas.evaluate('c => c === document.activeElement'))
        self.assertEqual(self.log(), [])

    def test_exit_releases_and_reaches_end(self):
        self.enter_canvas()
        self.keys.down('a')
        self.keys.press('F8')
        self.keys.up('a')
        self.assertEqual(self.log(), [[4,True,0], 'release'])
        self.assertIn('F8', self.page.locator(':focus').inner_text())
        self.keys.press('Shift+Tab')
        self.assertEqual(self.page.locator(':focus').inner_text(), 'Review replacement plan')
        self.keys.press('Shift+Tab')
        self.assertEqual(self.page.locator(':focus').inner_text(), 'End session')
        self.assertEqual(self.log(), [[4,True,0], 'release'])
        self.keys.press('Enter')
        self.assertEqual(self.log(), [[4,True,0], 'release', 'end'])

    def test_hint_and_deliberate_return(self):
        self.enter_canvas()
        description = self.canvas.get_attribute('aria-describedby')
        self.assertTrue(description)
        self.assertIn('F8', self.canvas.get_attribute('aria-keyshortcuts').split())
        hint = self.page.locator('[id="'+description+'"]')
        self.assertTrue(hint.is_visible())
        for name in ('F8', 'Shift+Tab', 'Escape'):
            self.assertIn(name, hint.inner_text())
        self.keys.press('F8')
        self.assertEqual(self.log(), ['release'])
        self.keys.press('Tab')
        self.keys.press('a')
        self.assertEqual(self.log(), ['release',[4,True,0],[4,False,0]])

    def test_view_only_skips_canvas_and_cannot_recapture_on_restore(self):
        self.enter_canvas()
        self.page.evaluate('renderViewer(false)')
        self.page.wait_for_selector('canvas:not([tabindex])')
        self.assertFalse(self.canvas.evaluate('c => c === document.activeElement'))
        self.assertIsNone(self.canvas.get_attribute('aria-describedby'))
        self.keys.press('a')
        self.page.evaluate('renderViewer(true)')
        self.page.wait_for_selector('canvas[tabindex="0"]')
        self.keys.press('a')
        self.assertEqual(self.log(), [])

    def test_held_enter_repeat_does_not_activate_local_end(self):
        self.enter_canvas()
        self.keys.down('Enter')
        self.keys.press('F8')
        self.keys.press('Shift+Tab')
        self.keys.press('Shift+Tab')
        self.assertEqual(self.page.locator(':focus').inner_text(),'End session')
        self.keys.down('Enter')
        self.keys.up('Enter')
        self.assertEqual(self.log(), [[40,True,0],'release'])
        self.keys.press('Enter')
        self.assertEqual(self.log()[-1],'end')

    def test_held_letter_reentry_requires_fresh_down(self):
        self.enter_canvas()
        self.keys.down('a')
        self.keys.down('a')
        self.keys.press('F8')
        self.keys.press('Tab')
        self.keys.down('a')
        self.keys.up('a')
        self.assertEqual(self.log(), [[4,True,0],[4,True,0],'release'])
        self.keys.press('a')
        self.assertEqual(self.log()[-2:],[[4,True,0],[4,False,0]])

    def test_control_loss_releases_held_and_drops_focus(self):
        self.enter_canvas()
        self.keys.down('a')
        self.page.evaluate('renderViewer(false)')
        self.page.wait_for_selector('canvas:not([tabindex])')
        self.assertFalse(self.canvas.evaluate('e=>document.activeElement===e'))
        self.assertEqual(self.page.get_by_role('button',name='Send F8 to remote computer').count(),0)
        self.page.evaluate('renderViewer(true)')
        self.page.wait_for_selector('canvas[tabindex="0"]')
        self.keys.up('a')
        self.assertEqual(self.log(), [[4,True,0],'release'])

    def test_host_consumes_f8_and_plain_f8_action(self):
        self.enter_canvas()
        self.page.evaluate('''() => {
          for (const type of ['keydown','keyup']) window.addEventListener(type,e=>{
            if (e.code==='F8') {e.stopImmediatePropagation();e.preventDefault()}
          }, true)
        }''')
        self.keys.press('F8')
        self.assertTrue(self.canvas.evaluate('e=>document.activeElement===e'))
        self.assertIn('Control+Alt+\\', self.canvas.get_attribute('aria-keyshortcuts').split())
        self.keys.press('Control+Alt+Backslash')
        self.assertIn('Ctrl+Alt+Backslash', self.page.locator(':focus').inner_text())
        self.assertEqual(self.log(), [[224,True,1],[226,True,5],'release'])
        self.keys.press('ArrowDown')
        self.assertEqual(self.page.locator(':focus').inner_text(),'Send F8 to remote computer')
        self.keys.down('Enter')
        self.keys.down('Enter')
        self.keys.up('Enter')
        self.assertEqual(self.log()[3:], [[65,True,0],[65,False,0]])
        self.keys.press('Tab')
        self.assertEqual(self.page.locator(':focus').inner_text(),'Next')

    def test_fresh_local_button_repeats_not_globally_suppressed(self):
        self.keys.press('Tab')
        self.keys.down('Enter')
        self.keys.down('Enter')
        self.keys.up('Enter')
        self.assertEqual(self.log(),['end','end'])

    def test_held_modifier_after_blur_does_not_leak(self):
        self.enter_canvas()
        self.keys.down('Shift')
        self.page.get_by_role('button',name='Send F8 to remote computer').focus()
        self.keys.press('Tab')
        self.keys.press('a')
        self.keys.up('Shift')
        self.assertEqual(self.log(),[[225,True,2],'release',[4,True,0],[4,False,0]])

    def test_unpaired_key_up_is_local(self):
        self.enter_canvas()
        self.keys.up('a')
        self.assertEqual(self.log(),[])

    def test_held_enter_on_control_removal_needs_fresh_press(self):
        self.enter_canvas()
        self.keys.down('Enter')
        self.page.evaluate('renderViewer(false)')
        self.page.wait_for_selector('canvas:not([tabindex])')
        for _ in range(5):
            self.keys.press('Shift+Tab')
            if self.page.evaluate('document.activeElement.textContent === "End session"'):
                break
        self.assertEqual(self.page.locator(':focus').inner_text(),'End session')
        self.keys.down('Enter')
        self.keys.up('Enter')
        self.assertEqual(self.log(),[[40,True,0],'release'])
        self.keys.press('Enter')
        self.assertEqual(self.log()[-1],'end')


if __name__ == '__main__':
    unittest.main(verbosity=2)
