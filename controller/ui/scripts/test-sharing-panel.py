"""Run with python3 scripts/test-sharing-panel.py after npm ci and Playwright Chromium setup."""

import os
from pathlib import Path
import subprocess
import time

from playwright.sync_api import expect, sync_playwright


ENTRY = '''
import { createRoot } from 'react-dom/client'
import { setToken } from './src/auth/tokenStorage'
import SharingPanel from './src/pages/SharingPanel'
setToken('test-only')
const root = createRoot(document.querySelector('main'))
root.render(<SharingPanel />)
window.unmountPanel = () => root.unmount()
'''


def run(page):
    url = 'http://sender.test/api/v1/federation/share'
    calls = []
    offer = dict(available=True, recipient='Pat', target='Studio', window='Slides', camera='Desk',
                 expires_at=int(time.time()) + 600, revision='rev1', state='ready', token='private-token')

    def respond(route):
        request = route.request
        assert request.headers['authorization'] == 'Bearer test-only'
        calls.append((request.method, request.url, request.post_data_json))
        route.fulfill(status=code, json=data)

    page.route(url + '**', respond)
    panel = page.get_by_role('region')
    code, data = 200, offer
    page.goto('http://sender.test/')
    for text in ['Share with Pat', 'Target: Studio', 'Window: Slides', 'Camera: Desk',
                 'View only', 'removes the recipient’s offer', 'does not revoke grants',
                 'guarantee that live streams stop', 'revoke access on the target']:
        expect(panel).to_contain_text(text)
    expect(panel).not_to_contain_text('private-token')

    refresh = panel.get_by_role('button', name='Refresh offer')
    send = panel.get_by_role('button', name='Send view-only offer')
    withdraw = panel.get_by_role('button', name='Withdraw offer')
    review = panel.get_by_role('checkbox', name='I’ve reviewed')
    verify = panel.get_by_role('checkbox', name='I’ve matched the full pinned fingerprint')
    expect(verify).to_have_count(0)
    expect(withdraw).to_have_count(0)
    expect(send).to_be_disabled()
    review.check()
    expect(send).to_be_enabled()
    data = dict(offer, recipient='Sam', revision='rev2')
    refresh.click()
    expect(panel).to_contain_text('Share with Sam')
    expect(review).not_to_be_checked()
    expect(send).to_be_disabled()
    review.check()
    code, data = 409, {'detail': 'private error'}
    send.click()
    expect(panel).to_contain_text('Could not confirm')
    expect(panel).not_to_contain_text('private error')
    expect(send).to_be_disabled()
    code, data = 200, dict(offer, revision='rev3')
    refresh.click()
    expect(review).not_to_be_checked()
    review.check()
    data = dict(offer, state='queued', revision='rev4')
    send.click()
    expect(panel).to_contain_text('queued')
    expect(send).to_have_count(0)
    expect(withdraw).to_be_enabled()
    data = dict(offer, state='delivered', revision='rev5')
    refresh.click()
    expect(panel).to_contain_text('delivered')
    expect(send).to_have_count(0)
    data = dict(offer, state='withdrawing')
    withdraw.click()
    expect(panel).to_contain_text('Withdrawing the offer')
    expect(panel.get_by_role('button')).to_have_count(1)
    for state in ['withdrawn', 'expired']:
        data = dict(offer, state=state)
        refresh.click()
        expect(panel).to_contain_text('Offer ' + state)
        expect(panel.get_by_role('button')).to_have_count(1)
    data = dict(offer, expires_at=int(time.time()) - 1)
    refresh.click()
    expect(send).to_be_disabled()
    data = {'available': False}
    refresh.click()
    expect(panel).to_have_count(0)
    data = dict(offer, state='delivered')
    page.reload()
    revoke = panel.get_by_role('button', name='Revoke both grants')
    expect(revoke).to_be_enabled()
    data = dict(offer, state='revoking')
    revoke.click()
    expect(panel).to_contain_text('Waiting for the receiver')
    data = dict(offer, state='revoked')
    refresh.click()
    expect(panel).to_contain_text('target revoked both grants')
    get = ('GET', url, None)
    assert calls == [get, get, ('POST', url + '/send', {'revision': 'rev2'}),
                     get, ('POST', url + '/send', {'revision': 'rev3'}),
                     get, ('POST', url + '/withdraw', {'revision': 'rev5'}),
                     get, get, get, get, get, ('POST', url + '/revoke', {'revision': 'rev1'}), get], calls

    clear = panel.get_by_role('button', name='Clear completed offer')
    expect(clear).to_have_count(0)
    page.clock.install()
    data = dict(offer, state='revoked', can_clear=True, revision='completed')
    refresh.click()
    expect(clear).to_be_enabled()
    data = {'available': False, 'picker': True}
    clear.click()
    expect(panel).to_have_count(0)
    assert calls[-1] == ('POST', url + '/clear', {'revision': 'completed'})
    count = len(calls)
    page.evaluate("Object.defineProperty(document, 'hidden', {value: true, configurable: true})")
    page.clock.fast_forward(6000)
    assert len(calls) == count
    page.evaluate('delete document.hidden')
    data = dict(offer, recipient='New recipient')
    page.clock.fast_forward(6000)
    expect(panel).to_contain_text('Share with New recipient')
    expect(review).not_to_be_checked()
    assert calls[count:] == [get]
    data = {'available': False, 'picker': True}
    refresh.click()
    expect(panel).to_have_count(0)
    page.evaluate('window.unmountPanel()')
    page.clock.fast_forward(12000)
    assert calls[count:] == [get, get]

    page.set_viewport_size({'width': 320, 'height': 720})
    pin = '0123456789abcdef' * 4
    client = 'client-' + 'x' * 100
    data = dict(offer, peer_sha256=pin, client=client)
    page.reload()
    expect(panel).to_contain_text('Pinned recipient fingerprint (SHA-256)')
    expect(panel).to_contain_text('independent, trusted channel')
    expect(panel).to_contain_text('Client: ' + client)
    expect(panel.locator('code')).to_have_text([client, pin])
    assert panel.evaluate('(el) => el.scrollWidth <= el.clientWidth')
    review.check()
    expect(send).to_be_disabled()
    verify.check()
    expect(send).to_be_enabled()
    for change in [dict(peer_sha256='f' * 64), dict(client='new-client')]:
        data = dict(data, **change)
        refresh.click()
        expect(panel.locator('code')).to_have_text([data['client'], data['peer_sha256']])
        expect(verify).not_to_be_checked()
        expect(review).not_to_be_checked()
        verify.check()
        expect(send).to_be_disabled()
        review.check()
        expect(send).to_be_enabled()

    code, data = 409, {'detail': 'stale revision'}
    send.click()
    expect(panel).to_contain_text('Could not confirm')
    expect(verify).not_to_be_checked()
    expect(review).not_to_be_checked()
    code = 200
    for partial in [dict(client=client), dict(peer_sha256=pin), dict(client=client, peer_sha256=pin[:-1])]:
        data = dict(offer, **partial)
        refresh.click()
        expect(panel.get_by_role('alert')).to_contain_text('identity is incomplete or invalid')
        review.check()
        expect(send).to_be_disabled()

    data = dict(offer, client=client, peer_sha256=pin, revision='current')
    refresh.click()
    expect(verify).not_to_be_checked()
    review.check()
    verify.check()
    data = dict(data, state='queued')
    send.click()
    expect(panel).to_contain_text('Offer queued')
    expect(panel.locator('code')).to_have_text([client, pin])
    expect(verify).to_have_count(0)
    assert calls[-1] == ('POST', url + '/send', {'revision': 'current'})
    data = {'available': False, 'picker': True, 'blocked': True, 'expired_revision': 'expired'}
    refresh.click()
    expect(page.get_by_role('alert')).to_contain_text('Offer delivery blocked')
    expect(send).to_have_count(0)
    page.get_by_role('button', name='Clear expired offer').click()
    assert calls[-1] == ('POST', url + '/clear', {'revision': 'expired'})


if __name__ == '__main__':
    bundle = subprocess.check_output(
        ['node_modules/.bin/esbuild', '--bundle', '--loader=tsx', '--jsx=automatic', '--format=esm'],
        cwd=Path(__file__).resolve().parents[1], input=ENTRY, text=True,
    )
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=os.getenv('CHROMIUM_PATH'))
        page = browser.new_page()
        errors = []
        page.on('pageerror', lambda error: errors.append(error))
        page.route('http://sender.test/', lambda route: route.fulfill(
            content_type='text/html', body='<main></main><script type="module" src="/app.js"></script>'))
        page.route('**/app.js', lambda route: route.fulfill(content_type='text/javascript', body=bundle))
        run(page)
        assert not errors, errors
        browser.close()
    print('SharingPanel Chromium checks passed')
