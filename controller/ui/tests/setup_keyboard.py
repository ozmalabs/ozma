"""Keyboard-only Setup regression against built controller/static/ui. No server or login."""
import datetime as dt
import os
import sys
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

ASSETS = Path(__file__).resolve().parents[2] / 'static/ui'
TARGET = 'desk-72a94be036574d839513cb1f5214952f._ozma._udp.local.'
LONG_TARGET = 'desk-' + 'b' * 58 + '.lab-' + 'a' * 43 + '._ozma._udp.local.'
CHECK = 'Check if Ozma can do this'
ACCEPT = 'Accept plan and request access'
RETRY = 'Retry same plan'
RESOLVE = 'I verified the request is resolved'
NOW = dt.datetime(2026, 12, 25, tzinfo=dt.timezone.utc)


def run(browser, width, case, fixed, height=800):
    target = LONG_TARGET if height < 800 else TARGET
    base = '/api/v1/nodes/' + target + '/setup-plans'
    page = browser.new_page(viewport={'width': width, 'height': height}, service_workers='block')
    page.set_default_timeout(4000)
    if case != 'navigation':
        page.clock.install(time=NOW)
        page.clock.pause_at(NOW + dt.timedelta(seconds=1))
    posts, errors, held = [], [], []
    page.on('pageerror', lambda e: errors.append(str(e)))

    def respond(route):
        req = route.request
        path = req.url.removeprefix('https://setup.invalid')
        if req.method == 'GET' and path.startswith('/ui/'):
            asset = ASSETS / ('index.html' if path in ('/ui/setup', '/ui/help', '/ui/nodes') else path[4:])
            if asset.resolve().is_relative_to(ASSETS) and asset.is_file():
                return route.fulfill(path=asset)
        if req.method == 'GET' and path.startswith('https://fonts.googleapis.com/'):
            return route.fulfill(content_type='text/css', body='')
        if req.method == 'GET' and path.startswith('/api/'):
            if path == '/api/v1/users/me':
                return route.fulfill(json={'auth_enabled': False, 'display_name': 'Test', 'role': 'member'})
            if path == '/api/v1/graph/devices':
                return route.fulfill(json={'devices': [{'id': 'node:' + target, 'name': 'Desk-' + 'T' * 110, 'type': 'node'},
                                                      {'id': 'node:other', 'name': 'Other', 'type': 'node'}]})
            return route.fulfill(json={})
        if req.method == 'POST':
            posts.append((path, req.post_data_json))
            if path == base:
                if case == 'preview-refusal':
                    return route.fulfill(status=409, json={'error': 'No route available. Check the computer.'})
                return route.fulfill(json={'capture_name': 'Synthetic-' + 'C' * 75, 'browser': True, 'plan': {
                    'plan_id': 'p1', 'request_id': 'r1', 'scope': 'controller-native',
                    'required_grants': ['view', 'control'], 'requirements': [],
                    'expires_at': (NOW + dt.timedelta(seconds=60)).isoformat(),
                    'alternatives': [{'id': 'direct', 'target': {'resource_id': target}}],
                }})
            if path == base + '/p1/accept':
                if case in ('changed-target', 'reselect'):
                    held.append(route)
                    return
                if case == 'refusal':
                    return route.fulfill(status=409, json={'error': 'No free session capacity.'})
                if case == 'pending' and len(posts) == 3:
                    quality = {'max_fps': 30, 'max_bitrate_kbps': 2000}
                    return route.fulfill(status=201, json={'session': {'id': 's1', 'state': 'pending_consent'},
                        'setup': {'feedback': {'plan_id': 'p1', 'request_id': 'r1', 'alternative_id': 'direct',
                                              'session_id': 's1', 'session_state': 'pending_consent'}},
                        'quality': {'requested': quality, 'effective': quality}})
                return route.abort()
        errors.append((req.method, path))
        route.abort()

    def button(name):
        return page.get_by_role('button', name=name, exact=True)

    def tab_to(control, backwards=False):
        expect(control).to_be_enabled()
        for _ in range(65):
            if control.evaluate('e => document.activeElement === e'):
                return
            page.keyboard.press('Shift+Tab' if backwards else 'Tab')
        raise AssertionError(f'Unreachable: {control}')

    def report(stage, locator):
        focus = {'refusal': 'setup-error', 'preview': 'setup-preview', 'expired': 'setup-expired',
                 'alert': 'setup-recovery', 'original target': 'setup-recovery', 'reconcile': 'setup-recovery',
                 'cleared': 'machines-heading', 'pending': 'setup-request-state'}
        if fixed and stage in focus:
            expect(page.locator('#' + focus[stage])).to_be_focused(timeout=1500)
        info = locator.evaluate('''el => {
          const focus = document.activeElement, r = el.getBoundingClientRect();
          const main = document.querySelector('main'), m = main.getBoundingClientRect();
          const left = Math.max(m.left, 0), right = Math.min(m.right, innerWidth);
          const top = Math.max(m.top, 0), bottom = Math.min(m.bottom, innerHeight);
          return {focus: focus.id || focus.tagName, inside: el.contains(focus),
            visible: r.left >= left-1 && r.right <= right+1 && r.top >= top-1 && r.bottom <= bottom+1,
            region: [r.x,r.y,r.width,r.height].map(Math.round), main: [m.x,m.width].map(Math.round),
            overflow: main.scrollWidth-main.clientWidth,
            outline: getComputedStyle(focus).outlineStyle,
            live: el.closest('[aria-live],[role=alert],[role=status]')?.getAttribute('aria-live') || el.getAttribute('role')}
        }''')
        print(width, case, stage, info)
        if fixed:
            if stage in focus:
                assert info['focus'] == focus[stage], info
            else:
                assert info['inside'], info
            assert info['outline'] != 'none', info
            if height < 800 and stage in ('alert', 'reconcile'):
                expect(locator.locator('strong')).to_be_in_viewport(ratio=1)
            else:
                assert info['visible'], info
            assert info['overflow'] == 0, info
            if stage in ('refusal', 'alert', 'reconcile'):
                assert info['live'] == 'alert'
            if stage in ('preview', 'expired', 'pending'):
                assert info['live'] == 'polite'
            if stage in ('accept', 'retry', 'resolve'):
                assert target in locator.evaluate('e => document.getElementById(e.getAttribute("aria-describedby")).innerText')
        return info

    page.route('**/*', respond)
    page.goto('https://setup.invalid/ui/setup')
    computer = page.get_by_role('combobox', name='Computer', exact=True)
    if case == 'navigation':
        computer.wait_for()
        nav = page.locator('nav').first
        links = nav.locator('a')
        names = links.all_inner_texts()
        assert 'Remote Apps' in names
        clipped = []
        for reverse in (False, True):
            for i in (reversed(range(len(names))) if reverse else range(len(names))):
                link = links.nth(i)
                tab_to(link, backwards=reverse)
                # Measure both link and text after the browser's focus scroll.
                bounds = link.evaluate('''async e => {
                  await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)));
                  const n = e.closest('nav').getBoundingClientRect();
                  const text = document.createRange(); text.selectNodeContents(e);
                  const clip = r => Math.ceil(Math.max(0,n.left-r.left,r.right-n.right,n.top-r.top,r.bottom-n.bottom));
                  return [clip(e.getBoundingClientRect()),clip(text.getBoundingClientRect())];
                }''')
                if max(bounds) > 1:
                    clipped.append((names[i], reverse, bounds))
        print(width, 'navigation links', len(names), 'clipped (label, reverse, [link,text])', clipped)
        if fixed:
            assert not clipped
        for name in ('Help', 'Nodes', 'Set up Ozma'):
            link = nav.get_by_role('link', name=name, exact=True)
            tab_to(link)
            page.keyboard.press('Enter')
            expect(link).to_have_attribute('aria-current', 'page')
            assert links.all_inner_texts() == names
            direction = nav.evaluate('e => getComputedStyle(e).flexDirection')
            assert direction == ('row' if width < 768 else 'column')
        computer.wait_for()
        assert not posts and not errors, errors
        page.close()
        return
    tab_to(computer)
    tab_to(button(CHECK))
    report('check', button(CHECK))
    page.keyboard.press('Enter')
    alert = page.get_by_role('alert')
    preview = page.locator('section[aria-labelledby="preview-heading"]')
    if case == 'preview-refusal':
        expect(alert).to_contain_text('No route available')
        report('refusal', alert)
    else:
        expect(button(ACCEPT)).to_be_enabled()
        report('preview', preview.get_by_text('Target:', exact=False))
        if fixed:
            page.keyboard.press('Enter')
        assert len(posts) == 1
        tab_to(button(ACCEPT))
        report('accept', button(ACCEPT))
        if case == 'expiry':
            page.clock.fast_forward(61000)
            expect(button(ACCEPT)).to_be_disabled()
            report('expired', preview.get_by_text('This preview expired.', exact=False))
            if fixed:
                page.keyboard.press('Tab')
                expect(page.get_by_role('link', name='Return to computer selection to check a fresh plan.')).to_be_focused()
            page.keyboard.press('Enter')
            if fixed:
                expect(page.locator('#machines-heading')).to_be_focused()
            assert len(posts) == 1
        else:
            page.keyboard.press('Space')
            if case in ('changed-target', 'reselect'):
                tab_to(computer, backwards=True)
                page.keyboard.press('ArrowDown')
                expect(computer).to_have_value('node:other')
                held.pop().abort()
                expect(alert).to_contain_text(target)
                expect(computer).to_be_focused()
                expect(button(RETRY)).to_have_count(0)
                if case == 'reselect':
                    page.keyboard.press('ArrowUp')
                    expect(computer).to_have_value('node:' + target)
                    tab_to(button(RETRY))
                    report('retry', button(RETRY))
                    if fixed:
                        expect(alert.locator('strong')).to_be_in_viewport(ratio=1)
                    assert len(posts) == 2 and posts[1] == (base + '/p1/accept', {'alternative_id': 'direct'})
                    assert not errors, errors
                    page.close()
                    return
                tab_to(page.get_by_role('link', name='Resolve the earlier access request in Permission review'))
                page.keyboard.press('Enter')
                if fixed:
                    expect(page.locator('#review-heading')).to_be_focused()
            expect(alert).to_contain_text(target)
            if case == 'changed-target':
                if fixed:
                    expect(alert.locator('strong')).to_be_in_viewport(ratio=1)
                print(width, 'changed selection: focus retained, no retry, original target', alert.locator('strong').inner_text())
            else:
                report('alert', alert)
                report('original target', alert.locator('strong'))
            if fixed and case != 'changed-target':
                page.keyboard.press('Enter')
            expect(button(CHECK)).to_be_disabled()
            expect(button(ACCEPT)).to_be_disabled()
            assert len(posts) == 2
            if case not in ('refusal', 'changed-target'):
                tab_to(button(RETRY))
                report('retry', button(RETRY))
                if fixed and height < 800:
                    expect(alert.locator('strong')).to_be_in_viewport(ratio=1)
                if case in ('pending', 'lost-again'):
                    with page.expect_request('**/accept'):
                        page.keyboard.press('Enter')
                    assert posts[1] == posts[2]
                if case == 'lost-again':
                    expect(button(RETRY)).to_have_count(0)
                    expect(alert).to_contain_text(target)
                    report('alert', alert)
                    page.keyboard.press('Enter')
                    expect(button(CHECK)).to_be_disabled()
                    assert len(posts) == 3
                if case == 'pending':
                    expect(button('Refresh approval status')).to_be_enabled()
                    report('pending', page.get_by_text('Request target:', exact=False))
                    expect(button('Start approved session')).to_have_count(0)
                    assert len(posts) == 3
            if case not in ('pending', 'changed-target'):
                page.clock.fast_forward(61000)
                expect(button(RESOLVE)).to_be_enabled()
                report('reconcile', alert)
                if fixed:
                    page.keyboard.press('Enter')
                    expect(button(CHECK)).to_be_disabled()
                tab_to(button(RESOLVE))
                report('resolve', button(RESOLVE))
                page.keyboard.press('Enter')
                expect(button(CHECK)).to_be_enabled()
                report('cleared', button(CHECK))
                if fixed:
                    page.keyboard.press('Enter')
                expect(button(ACCEPT)).to_be_disabled()
                assert len(posts) == (3 if case == 'lost-again' else 2)
    assert len(posts) == {'preview-refusal': 1, 'expiry': 1, 'pending': 3, 'lost-again': 3}.get(case, 2)
    assert posts[0][0] == base
    assert all(post == (base + '/p1/accept', {'alternative_id': 'direct'}) for post in posts[1:])
    assert not errors, errors
    page.close()


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ.get('C4_CHROMIUM'), args=['--disable-gpu'])
        fixed = sys.argv[1:] != ['baseline']
        for width, height in ((390, 800), (320, 568), (768, 800), (1366, 800)):
            run(browser, width, 'navigation', fixed, height)
        for width, height in ((320, 568), (360, 640)):
            run(browser, width, 'lost-again', fixed, height)
            run(browser, width, 'reselect', fixed, height)
        for width in (1366, 390):
            for case in ('preview-refusal', 'expiry', 'refusal', 'lost', 'pending', 'lost-again', 'changed-target'):
                run(browser, width, case, fixed)
        browser.close()
        print('Completed 22 keyboard scenarios')
