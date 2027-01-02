"""Run with python3 scripts/test-receiving-panel.py after npm ci and Playwright Chromium setup."""

import os
from pathlib import Path
import subprocess
import time

from playwright.sync_api import expect, sync_playwright


ENTRY = '''
import { createRoot } from 'react-dom/client'
import { setToken } from './src/auth/tokenStorage'
import ReceivingPanel from './src/pages/ReceivingPanel'
setToken('test-only')
const root = createRoot(document.querySelector('main'))
root.render(<ReceivingPanel />)
window.unmount = () => root.unmount()
window.hide = hidden => {
  Object.defineProperty(document, 'hidden', { configurable: true, value: hidden })
  document.dispatchEvent(new Event('visibilitychange'))
}
Notification.requestPermission = () => { throw Error('Unexpected notification permission request') }
'''


def run(page):
    url = 'http://receiver.test/api/v1/federation/pair'
    calls = []
    responses = {}
    offer = dict(available=True, target='Studio', window='Slides', camera='Desk',
                 expires_at=int(time.time()) + 600, revision='rev1', state='offered')

    def respond(route):
        request = route.request
        assert request.headers['authorization'] == 'Bearer test-only'
        calls.append((request.method, request.url, request.post_data_json))
        status, body = responses.get(request.url, (code, data))
        route.fulfill(status=status, json=body)

    page.route(url + '**', respond)
    panel = page.get_by_role('region')
    page.clock.install()
    code, data = 404, {}
    with page.expect_response(url):
        page.goto('http://receiver.test/')
    live = page.locator('[aria-live="polite"]')
    expect(live).to_be_empty()
    original_live = live.element_handle()
    page.evaluate('hide(true)')
    page.clock.run_for(15000)
    assert calls == [('GET', url, None)]
    for code, data in [(200, {'available': False}), (503, {}), (200, offer)]:
        with page.expect_response(url):
            if len(calls) == 1:
                page.evaluate('hide(false)')
            else:
                page.clock.fast_forward(5100)
        page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
        if data != offer:
            expect(panel).to_have_count(0)
    expect(live).to_contain_text('New view-only offer from Studio')
    assert original_live.evaluate('node => node.isConnected')
    page.clock.run_for(10000)
    assert calls == [('GET', url, None)] * 4
    calls.clear()
    for text in ['Studio', 'Window: Slides', 'Camera: Desk', 'native QUIC']:
        expect(panel).to_contain_text(text)

    def button(name):
        return panel.get_by_role('button', name=name)

    refresh = button('Refresh target consent')
    start = button('Start receiver access')
    launch = button('Open native viewer')
    data = dict(offer, state='pending', revision='rev2', can_launch=True)
    button('Request view only for both').click()
    expect(panel).to_contain_text('Waiting')
    expect(start).to_have_count(0)
    expect(launch).to_have_count(0)
    expect(live).to_be_empty()
    page.clock.run_for(10000)
    expect(button('Cancel request')).to_be_enabled()
    data = dict(offer, state='approved', revision='rev3')
    refresh.click()
    expect(start).to_be_enabled()
    code, data = 409, {'detail': 'private error'}
    start.click()
    expect(panel).to_contain_text('Could not confirm')
    expect(panel).not_to_contain_text('private error')
    expect(start).to_be_disabled()
    code, data = 200, dict(offer, state='approved', revision='rev4')
    refresh.click()
    expect(start).to_be_enabled()
    data = dict(offer, state='active', revision='rev5', session_id='private-id')
    start.click()
    expect(panel).to_contain_text('access is active')
    expect(panel).not_to_contain_text('private-id')
    expect(launch).to_have_count(0)
    data = dict(data, can_launch=True)
    refresh.click()
    expect(launch).to_be_enabled()
    page.clock.run_for(10000)
    assert all(path != url + '/launch' for _, path, _ in calls)
    data = dict(data, can_launch=False)
    launch.click()
    expect(panel).to_contain_text('launch requested')
    expect(panel).to_contain_text('confirm playback')
    expect(launch).to_have_count(0)
    data = dict(offer, state='ended')
    button('Stop receiver access').click()
    expect(panel).to_contain_text('has ended')
    expect(panel).not_to_contain_text('launch requested')
    expect(panel.get_by_role('button')).to_have_count(1)
    data = dict(offer, expires_at=int(time.time()) - 1)
    refresh.click()
    expect(button('Request view only for both')).to_be_disabled()
    assert calls == [
        ('POST', url + '/request', {'revision': 'rev1'}), ('GET', url, None),
        ('POST', url + '/start', {'revision': 'rev3'}), ('GET', url, None),
        ('POST', url + '/start', {'revision': 'rev4'}), ('GET', url, None),
        ('POST', url + '/launch', {'revision': 'rev5'}),
        ('POST', url + '/stop', {'revision': 'rev5'}), ('GET', url, None),
    ]
    data = {'available': False}
    refresh.click()
    expect(panel).to_have_count(0)
    with page.expect_response(url):
        page.clock.fast_forward(5100)
    page.evaluate('unmount()')
    calls.clear()
    page.evaluate('hide(true); hide(false)')
    page.clock.run_for(15000)
    assert not calls

    east = url + '/inbox/east'
    west = url + '/inbox/west'
    code, data = 200, {'available': False, 'inboxes': [{'sender': 'east'}, {'sender': 'west'}]}
    responses[east] = 200, offer
    responses[west] = 200, {'available': False}
    with page.expect_response(west):
        page.reload()
    first = page.get_by_role('region', name='Receive from east (Studio)')
    second = page.get_by_role('region', name='Receive from west (Studio)')
    expect(first).to_be_visible()
    expect(second).to_have_count(0)
    expect(live).to_have_count(2)
    page.evaluate('hide(true)')
    page.clock.run_for(15000)
    assert sorted(calls) == [('GET', path, None) for path in (url, east, west)]
    calls.clear()
    responses[west] = 200, dict(offer, revision='west1', state='active', can_launch=True)
    page.evaluate('hide(false)')
    expect(second).to_be_visible()
    assert first.get_attribute('aria-labelledby') != second.get_attribute('aria-labelledby')
    responses[east + '/request'] = 409, {}
    first.get_by_role('button', name='Request view only for both').click()
    expect(first).to_contain_text('Could not confirm')
    responses[west + '/launch'] = 200, dict(offer, revision='west1', state='active', can_launch=False)
    second.get_by_role('button', name='Open native viewer').click()
    expect(second).to_contain_text('launch requested')
    expect(first).to_contain_text('Could not confirm')
    responses[east] = 404, {}
    page.evaluate('hide(true)')
    first.get_by_role('button', name='Refresh target consent').click()
    expect(first).to_have_count(0)
    with page.expect_response(east):
        page.evaluate('hide(false)')
    expect(second).to_contain_text('launch requested')
    assert calls == [
        ('GET', west, None), ('POST', east + '/request', {'revision': 'rev1'}),
        ('POST', west + '/launch', {'revision': 'west1'}),
        ('GET', east, None), ('GET', east, None),
    ], calls
    page.evaluate('unmount()')
    calls.clear()
    page.evaluate('hide(true); hide(false)')
    page.clock.run_for(15000)
    assert not calls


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
        page.route('http://receiver.test/', lambda route: route.fulfill(
            content_type='text/html', body='<main></main><script src="/app.js"></script>'))
        page.route('**/app.js', lambda route: route.fulfill(content_type='text/javascript', body=bundle))
        run(page)
        assert not errors, errors
        browser.close()
    print('ReceivingPanel Chromium checks passed')
