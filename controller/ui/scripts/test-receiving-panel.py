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
createRoot(document.querySelector('main')).render(<ReceivingPanel />)
'''


def run(page):
    url = 'http://receiver.test/api/v1/federation/pair'
    calls = []
    offer = dict(available=True, target='Studio', window='Slides', camera='Desk',
                 expires_at=int(time.time()) + 600, revision='rev1', state='offered')

    def respond(route):
        request = route.request
        assert request.headers['authorization'] == 'Bearer test-only'
        calls.append((request.method, request.url, request.post_data_json))
        route.fulfill(status=code, json=data)

    page.route(url + '**', respond)
    panel = page.get_by_role('region')
    for code, data in [(404, {}), (200, {'available': False}), (200, offer)]:
        with page.expect_response(url):
            page.goto('http://receiver.test/')
        page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
        if data != offer:
            expect(panel).to_have_count(0)
    assert calls == [('GET', url, None)] * 3
    calls.clear()
    for text in ['Studio', 'Window: Slides', 'Camera: Desk', 'native QUIC']:
        expect(panel).to_contain_text(text)

    def button(name):
        return panel.get_by_role('button', name=name)

    refresh = button('Refresh target consent')
    start = button('Start receiver access')
    data = dict(offer, state='pending', revision='rev2')
    button('Request view only for both').click()
    expect(panel).to_contain_text('Waiting')
    expect(start).to_have_count(0)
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
    data = dict(offer, state='ended')
    button('Stop receiver access').click()
    expect(panel).to_contain_text('has ended')
    expect(panel.get_by_role('button')).to_have_count(1)
    data = dict(offer, expires_at=int(time.time()) - 1)
    refresh.click()
    expect(button('Request view only for both')).to_be_disabled()
    assert calls == [
        ('POST', url + '/request', {'revision': 'rev1'}), ('GET', url, None),
        ('POST', url + '/start', {'revision': 'rev3'}), ('GET', url, None),
        ('POST', url + '/start', {'revision': 'rev4'}),
        ('POST', url + '/stop', {'revision': 'rev5'}), ('GET', url, None),
    ]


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
