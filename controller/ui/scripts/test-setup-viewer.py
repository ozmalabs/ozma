"""Run with python3 scripts/test-setup-viewer.py after npm ci and Playwright Chromium setup."""

import os
from pathlib import Path
import subprocess

from playwright.sync_api import sync_playwright


ENTRY = r'''
import { createRoot } from 'react-dom/client'
import { flushSync } from 'react-dom'
import SetupViewer from './src/pages/SetupViewer'

const root = createRoot(document.querySelector('main'))
window.pictures = []
window.failures = []
window.clients = []
window.mount = id => flushSync(() => root.render(id && <SetupViewer
  offer={{ id }} certificate="test" control={true}
  onPicture={ready => pictures.push(ready)} onFailure={reason => failures.push(reason)} />))
// Keep cancelled callbacks callable to exercise tasks already queued at shutdown.
window.requestAnimationFrame = callback => { window.tick = callback; return 1 }
window.cancelAnimationFrame = () => { window.tick = null }
window.pixel = () => [...surface.getContext('2d').getImageData(0, 0, 1, 1).data]
mount('first')
window.surface = document.querySelector('canvas')
'''

CLIENT = r'''
export default async function init() {}
export class OzmaClient {
  static async connect(canvas) {
    const client = new OzmaClient()
    client.paint = color => {
      canvas.width = 4
      canvas.height = 3
      const ctx = canvas.getContext('2d')
      ctx.fillStyle = color
      ctx.fillRect(0, 0, 4, 3)
      client.frames++
    }
    clients.push(client)
    if (window.defer) await new Promise(resolve => window.resume = resolve)
    return client
  }
  frames = 0
  closes = 0
  status() { return window.initialStatus || 'connected' }
  stats() { return { videoFrames: this.frames } }
  set_listener(listener) { this.emit = listener }
  release_all() {}
  close() { this.closes++; this.emit?.({type: 'closed'}) }
}
'''


def run(page):
    js = page.evaluate
    blank = [0, 0, 0, 0]
    for event in [
        {'type': 'closed'}, {'type': 'bye'}, {'type': 'error', 'detail': 'lost'},
        {'type': 'session', 'detail': 'Rejected'},
        {'type': 'event', 'detail': 'StateChanged { session_id: SessionId(1), state: TimedOut }'},
        {'type': 'event', 'detail': 'Ended { session_id: SessionId(1), reason: Normal }'},
        None,  # React teardown on terminal session refresh
    ]:
        page.goto('http://viewer.test/')
        page.wait_for_function('!!window.tick', polling=10)
        js('''() => {
          const c = clients[0]
          c.emit({type:'error', detail:'The connection does not own target input'})
          c.paint('red'); tick()
          window.late = tick
          c.paint('green')
        }''')
        assert js('pixel()') == [255, 0, 0, 255]
        js('event => event ? clients[0].emit(event) : mount(null)', event)
        assert js('pixel()') == blank and js('tick === null'), event
        js("clients[0].paint('blue'); late(); clients[0].emit({type:'error'})")
        assert js('pixel()') == blank and js('tick === null'), event
        assert js('pictures') == [True, False] and js('clients[0].closes') == 1
        assert js('failures') == (['lost'] if event and event['type'] == 'error' else [])

    page.goto('http://viewer.test/')
    page.wait_for_function('!!window.tick', polling=10)
    js("window.late = tick; clients[0].emit({type:'closed'}); clients[0].paint('red'); late()")
    assert js('pictures') == [False] and js('pixel()') == blank

    page.goto('http://viewer.test/')
    page.wait_for_function('!!window.tick', polling=10)
    js("clients[0].paint('red'); tick(); window.late = tick; window.defer = true; mount('pending')")
    assert js('pixel()') == blank
    page.wait_for_function('!!window.resume', polling=10)
    js("window.defer = false; mount('new')")
    page.wait_for_function('!!window.tick', polling=10)
    js("clients[2].paint('blue'); tick(); clients[0].paint('red'); late(); clients[1].paint('red'); resume()")
    assert js('clients[1].closes') == 1
    assert js("surface === document.querySelector('canvas') && pixel()") == [0, 0, 255, 255]
    js("window.initialStatus = 'closed'; mount('already closed')")
    page.wait_for_function('clients[3]?.closes === 1', polling=10)
    assert js('pixel()') == blank and js('tick === null')


if __name__ == '__main__':
    bundle = subprocess.check_output(
        ['node_modules/.bin/esbuild', '--bundle', '--loader=tsx', '--jsx=automatic'],
        cwd=Path(__file__).resolve().parents[1], input=ENTRY, text=True,
    )
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=os.getenv('CHROMIUM_PATH'))
        page = browser.new_page()
        errors = []
        page.on('pageerror', lambda error: errors.append(error))
        page.route('http://viewer.test/', lambda route: route.fulfill(
            content_type='text/html', body='<main></main><script src="/app.js"></script>'))
        page.route('**/app.js', lambda route: route.fulfill(content_type='text/javascript', body=bundle))
        page.route('**/ozma_web.js', lambda route: route.fulfill(content_type='text/javascript', body=CLIENT))
        run(page)
        assert not errors, errors
        browser.close()
    print('SetupViewer Chromium checks passed')
