#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Isolated C4 Setup verifier. Persist only synthetic pixels and allowlisted facts."""

import base64
import hashlib
import io
import json
import os
import signal
import time
from pathlib import Path

import httpx
from PIL import Image
from playwright.sync_api import sync_playwright

from verify_window import picture_state, until


CONTROLLER = 'http://127.0.0.1:7380'
NODE = 'http://127.0.0.1:7382'
TARGET = 'c4-xvfb-fixture'
FRAME = '/api/v1/apps/browser-scene/remote-display-ir'
DRAW = '''
window.draws = 0; window.failed = 0; window.drop = true;
const draw = CanvasRenderingContext2D.prototype.drawImage;
CanvasRenderingContext2D.prototype.drawImage = function(source, ...args) {
    if (!(source instanceof VideoFrame) || this.canvas.getAttribute('aria-label') !== 'Remote picture')
        return draw.call(this, source, ...args);
    if (window.drop) { window.failed++; throw new Error('fixture draw failure'); }
    draw.call(this, source, ...args);
    window.draws++;
};'''

# Capture lifecycle notifications only. Do not retain any control payloads,
# offers, addresses, URLs or tokens. The hook delegates to the real browser.
TRACE = '''
const closeTransport = WebTransport.prototype.close;
WebTransport.prototype.close = function(...args) {
    console.info('c4:transport-close');
    return closeTransport.apply(this, args);
};
addEventListener('pagehide', event => console.info(event.persisted ? 'c4:cached' : 'c4:pagehide'));
document.addEventListener('visibilitychange', () => {
    if (document.hidden) console.info('c4:hidden');
});'''


def measure_cleanup(node, session, page, mode, click, target, step, record):
    """Sample terminal state and independent target release on the same clock."""
    initial = checked(node.get(session))
    assert initial['setup']['owns_input'] and target(step) is not None
    client_id = initial['session']['spec']['client_id']
    sid = initial['session']['id']
    stamp = Path('neutral.clock')
    stamp.unlink(missing_ok=True)
    log = Path('session.clock')
    offset = log.stat().st_size
    wall_ms = time.time() * 1000
    started = time.monotonic()

    def elapsed():
        return round((time.monotonic() - started) * 1000)

    if mode == 'graceful':
        click('End session', '/' + sid + '/stop')
    elif mode == 'abrupt':
        # Crash only this disposable headless browser. No pagehide, React
        # cleanup or keyboard release from the automation driver.
        cdp = page.context.browser.new_browser_cdp_session()
        processes = cdp.send('SystemInfo.getProcessInfo')['processInfo']
        pid, = (p['id'] for p in processes if p['type'] == 'browser')
        fd = os.pidfd_open(pid)
        try:
            # Require this launcher's unique scratch profile, executable and
            # network namespace before killing just the headless process.
            proc = Path('/proc') / str(pid)
            args = (proc / 'cmdline').read_bytes().split(b'\0')
            assert (proc / 'exe').samefile(os.environ['C4_CHROMIUM'])
            assert (proc / 'ns/net').samefile('/proc/self/ns/net')
            assert any(arg.startswith(b'--headless') for arg in args)
            assert any(arg.startswith(b'--user-data-dir=' + os.fsencode(os.environ['TMPDIR']) + b'/') for arg in args)
            signal.pidfd_send_signal(fd, signal.SIGKILL)
        finally:
            os.close(fd)
    else:
        page.close()

    record['action_return_ms'] = elapsed()
    while elapsed() < 40000:
        status = checked(node.get(session))
        state = status['session']['state']
        owner = status['setup']['owns_input']
        if not owner:
            record.setdefault('ownership_lost_ms', elapsed())
        if state == 'ended':
            record.setdefault('terminal_observed_ms', elapsed())
            record['reason'] = status['session']['end_reason']
        if 'release_observed_ms' not in record and target(step + 1) is not None:
            record.update(release_observed_ms=elapsed(), state_at_release=state, owner_at_release=owner)
        if state == 'ended' and not owner and 'release_observed_ms' in record:
            break
        time.sleep(.05 if elapsed() < 2000 else .15)
    else:
        raise AssertionError('missing target release, ownership drop or terminal state')

    assert record['reason'] == ('admin_terminated' if mode == 'graceful' else 'client_disconnected')

    def events_since_action():
        with log.open() as stream:
            stream.seek(offset)
            events = [line.split() for line in stream if line.endswith('\n')]
        return events if any(label == 'manager_end' for label, _ in events) else None

    for label, timestamp in until(events_since_action, 'manager end'):
        record.setdefault(label + '_ms', round(float(timestamp) - wall_ms))
    record['sink_neutral_ms'] = round((int(stamp.read_text()) / 1e9 - started) * 1000)
    assert 0 <= record['sink_neutral_ms'] <= record['release_observed_ms']
    resume = node.post(session + '/resume', json={'client_id': client_id})
    assert resume.status_code == 409
    record['resume_after_end_status'] = resume.status_code
    if mode == 'graceful':
        page.close()
    print(mode, {k: v for k, v in record.items() if k.endswith('_ms') or k in ('reason', 'events', 'state_at_release', 'owner_at_release')}, flush=True)


def check_lifetime(record):
    # A released sink or a changed marker cannot substitute for session end.
    # This separates the idle-timeout path from intentional browser teardown;
    # the diagnostic bound is not a product latency budget.
    if record['mode'] == 'abrupt':
        assert not record['events'], 'process loss unexpectedly ran document cleanup'
        print('Abrupt loss: observe actual held-input duration; no prompt-release claim.')
        return
    if record['mode'] == 'tab':
        if os.getenv('C4_BASELINE_VIEWER'):
            print('Baseline diagnostic only: recording v1 tab teardown.')
            return
        assert 'pagehide' in record['events'] and 'transport-close' in record['events']
    for key in ('sink_neutral_ms', 'release_observed_ms', 'ownership_lost_ms', 'terminal_observed_ms'):
        assert record[key] < 5000, f'{key} fell back to delayed cleanup'


def checked(response):
    if not response.is_success:
        raise AssertionError(f'HTTP {response.status_code}')
    return response.json() if response.content else None


def picture_number(image):
    cells = [image.getpixel((141 + i * 10, 464))[0] for i in range(48)]
    if any(60 < value < 195 for value in cells):
        return None
    word = sum((value >= 195) << i for i, value in enumerate(cells))
    return word >> 32 if word & 0xffffffff == int(os.environ['C4_PICTURE_ID']) else None


def matches(image, step, after=0):
    state = picture_state(image)
    if not state or abs(state[0] - 144) > 3:
        return False
    red, green, _ = image.getpixel((40, 460))[:3]
    shade = image.getpixel((104, 460))[:3]
    return ((picture_number(image) or 0) > after
            and all(abs(channel - (20 + step * 24)) < 12 for channel in shade)
            and (green > 160 and red < 75 if step % 2 else red > 100 and green < 75))


def run(browser, client, node, output):
    instance = json.loads(Path('instance.json').read_text())
    window = {'instance': instance, 'window_id': 'main'}
    binding = {'window': window, 'binding_id': 'setup', 'display_id': 'setup',
               'receiver': {'scope': 'c4-loopback', 'resource_id': 'setup'}}
    print('register and bind', flush=True)
    binding_info = checked(node.get('/api/v1/sessions/setup'))
    assert binding_info['browser'] and binding_info['capture_id'] == 'x11'
    checked(client.post('/api/v1/nodes/register', json={
        'id': TARGET, 'host': '127.0.0.1', 'api_port': '7382', 'cap': 'capture,input',
        'api_token': os.environ['OZMA_API_TOKEN'],
    }))
    assert checked(client.put(FRAME + '/bindings', json=binding)) == binding

    def target(step, after=-1):
        doc = checked(client.get(FRAME, params={
            'host_scope': instance['host']['scope'],
            'host_resource_id': instance['host']['resource_id'],
            'instance_id': instance['instance_id'], 'binding_id': 'setup',
        }))
        assert next(n for n in doc['graph']['nodes'] if n['kind'] == 'window')['window'] == window
        values = {n['id']: n['value'] for n in doc['nodes']}
        if (values['key_down'], values['key_up']) == ((step + 1) // 2, step // 2) and values['video_frame'] > after:
            return values['video_frame']

    report = []
    previous_id = None
    lifecycle = os.getenv('C4_LIFECYCLE')
    trials = [('disconnect', 0), ('revoke', 4), ('restart', 6), ('reapprove', 6)]
    if lifecycle:
        trials = [('graceful', 0), ('tab', 2), ('abrupt', 4)]
    for mode, baseline in trials:
        print(mode, 'login', flush=True)
        page = browser.new_page()
        page.set_default_timeout(12000)
        page.add_init_script(DRAW)
        events = []
        if lifecycle:
            page.add_init_script(TRACE)
            page.on('console', lambda msg: events.append(msg.text[3:]) if msg.text in (
                'c4:pagehide', 'c4:cached', 'c4:hidden', 'c4:transport-close') else None)
        page.goto(CONTROLLER + '/ui/setup')
        page.locator('[autocomplete=username]').fill('viewer')
        page.locator('[type=password]').fill(os.environ['C4_PASSWORD'])
        page.locator('[type=submit]').click()
        print(mode, 'preview', flush=True)
        page.locator('select').filter(has=page.locator('option[value="node:c4-xvfb-fixture"]')).first.select_option('node:' + TARGET)

        def button(label):
            return page.get_by_role('button', name=label, exact=True)

        def click(label, suffix):
            with page.expect_response(lambda r: r.request.method == 'POST' and r.url.endswith(suffix)) as event:
                button(label).click()
            response = event.value
            if not response.ok:
                print([s for s in ('refused', 'timed out', 'unreachable', 'token', 'not found', 'unauthorized', 'invalid', 'permission', 'consent', 'capacity') if s in response.text().lower()])
            assert response.ok, f'{label}: {response.status}'
            return response.json()

        plan = click('Check if Ozma can do this', '/setup-plans')['plan']
        alternative, = plan['alternatives']
        assert alternative['route_id'] == 'webtransport:x11' and alternative['target']['resource_id'] == TARGET
        print(mode, 'accept', flush=True)
        pending = click('Accept plan and request access', f"/{plan['plan_id']}/accept")
        sid = pending['session']['id']
        assert sid != previous_id and pending['session']['state'] == 'pending_consent'
        assert not pending.get('offer') and not button('Start approved session').count()
        ids = {key: plan[key] for key in ('request_id', 'plan_id')}
        ids['alternative_id'] = alternative['id']
        session = '/api/v1/sessions/' + sid
        assert node.post(session + '/start').status_code == 409
        print(mode, 'local approval and start', flush=True)
        approval = httpx.post(NODE + '/api/v1/local/consent/' + sid + '/approve', headers={'Origin': NODE})
        checked(approval)
        button('Refresh approval status').click()
        started = click('Start approved session', '/' + sid + '/start')
        assert started['session']['id'] == sid and 'control' in started['session']['permissions']
        ids['session_id'] = sid
        assert all(started['setup']['feedback'][k] == v for k, v in ids.items())
        record = {k: hashlib.sha256(v.encode()).hexdigest()[:16] for k, v in ids.items()}
        record.update(mode=mode, observations=[])
        report.append(record)
        canvas = page.locator('canvas[aria-label="Remote picture"]')
        print(mode, 'failed draw check', flush=True)
        assert started.get('offer') and started.get('browser_certificate')
        canvas.wait_for()
        page.wait_for_function('window.failed >= 10 || !document.querySelector("canvas[aria-label]") || window.draws > 0', timeout=15000)
        if page.evaluate('window.failed') < 10:
            text = page.locator('body').inner_text().lower()
            print('receiver diagnostic:', [s for s in ('permission', 'connection failed', 'did not return', 'no picture', 'could not connect', 'certificate', 'invalid', 'expired', 'transport', 'unsupported', 'denied', 'failed to fetch', 'ended', 'refused', 'error', 'network', 'closed', 'cannot', 'rejected') if s in text])
            raise AssertionError('Setup receiver failed before draw')
        assert page.evaluate('window.draws') == 0 and not page.get_by_text('First picture drawn on this canvas.').count()
        page.evaluate('window.drop = false')
        page.get_by_text('First picture drawn on this canvas.').wait_for()
        page.locator('canvas[aria-label="Remote picture"][tabindex="0"]').wait_for()
        record['failed_draws_before_first_picture'] = page.evaluate('window.failed')

        def acknowledged():
            setup = checked(node.get(session))['setup']
            assert all(setup['feedback'][k] == v for k, v in ids.items())
            if not setup['feedback']['outcomes']:
                return None
            assert setup['feedback']['outcomes'] == [
                {'requirement': 'input', 'outcome': {'status': 'acknowledged'}}
            ]
            reasons = {r['requirement']: r['reason'] for r in setup['residuals']}
            assert 'unverified' in reasons['input'] and 'no receiver' in reasons['picture']
            return True

        def pixels():
            count, url = canvas.evaluate('(c) => [window.draws, c.toDataURL()]')
            return count, Image.open(io.BytesIO(base64.b64decode(url.split(',')[1])))

        def observe(step, action=None):
            print(mode, 'observation', step, flush=True)
            before = until(lambda: target(step - 1 if action else step), 'target baseline')
            if action:
                canvas.focus()
                action('a')
            fresh = until(lambda: target(step, before), 'independent target change')
            draws = page.evaluate('window.draws')

            def snapshot():
                count, image = pixels()
                return (count, image) if count > draws and matches(image, step, fresh) else None

            count, image = until(snapshot, 'fresh matching canvas')
            number = picture_number(image)
            assert not matches(image, step, number)
            until(lambda: target(step, number), 'publisher progressed past observed frame')
            assert not matches(image, step + 1) and not matches(Image.new('RGB', image.size), step)
            if step >= 2:
                assert not matches(image, step - 2)
            image.save(output / f'{mode}-{step}.png')
            record['observations'].append({'transition': step, 'publisher_frame': fresh, 'visible_frame': number,
                                           'receiver_draw': count})

        observe(baseline)
        if lifecycle and mode == 'tab':
            # A persisted pagehide is simulated explicitly. It may release held
            # input, but the real transport must stay usable for the next action.
            page.evaluate("window.dispatchEvent(new PageTransitionEvent('pagehide', {persisted: true}))")
            assert 'cached' in events and 'transport-close' not in events
            record['simulated_cached_hide'] = True
            events.clear()
        if mode == 'restart':
            print('restart active node with neutral input', flush=True)
            Path('restart.node').touch()
            until(lambda: True if Path('restarted').exists() and Path('listener.ready').exists() else None, 'node restart')
            assert node.get(session).status_code == 404 and node.post(session + '/start').status_code == 404
            record['after_node_restart_status'] = 404
            page.close()
            previous_id = sid
            continue
        # KeyB is recorded only at the test sink. Require both edges and
        # independent evidence that newer target and viewer frames stay neutral.
        assert acknowledged() is None
        canvas.focus()
        edges = Path('sink-only.edges')
        previous = edges.read_bytes() if edges.exists() else b''
        page.keyboard.up('a')
        assert acknowledged() is None, 'unexpected acknowledgement of orphan key-up'
        page.keyboard.down('b')
        until(lambda: True if edges.exists() and edges.read_bytes() == previous + b'D' else None,
              'paired probe down at sink')
        page.keyboard.up('b')
        until(lambda: True if edges.read_bytes() == previous + b'DU' else None, 'paired probe up at sink')
        until(acknowledged, 'sink acknowledgement without application change')
        first = record['observations'][0]
        until(lambda: target(baseline, first['publisher_frame']), 'unchanged application')
        after_pair = until(lambda: target(baseline), 'target after both sink edges')
        fresh = until(lambda: target(baseline, after_pair), 'new unchanged publisher frame after pair')
        until(lambda: True if matches(pixels()[1], baseline, fresh) else None, 'fresh neutral picture after pair')
        count, unrelated = pixels()
        assert count > first['receiver_draw'] and matches(unrelated, baseline)
        assert not matches(unrelated, baseline + 1) and target(baseline + 1) is None
        assert matches(unrelated, baseline, fresh) and edges.read_bytes() == previous + b'DU'
        visible = picture_number(unrelated)
        later = until(lambda: target(baseline, visible), 'unchanged target past neutral picture')
        record['sink_probe'] = dict(edges=edges.read_bytes()[len(previous):].decode(),
                                    after_pair=after_pair, publisher=fresh, visible=visible, later=later)
        record['sink_only_rejected'] = True
        observe(baseline + 1, page.keyboard.down)
        if lifecycle:
            record['events'] = events
            measure_cleanup(node, session, page, mode, click, target, baseline + 1, record)
            (output / 'lifecycle.json').write_text(json.dumps(report, indent=2) + '\n')
            check_lifetime(record)
            previous_id = sid
            continue
        if mode == 'disconnect':
            observe(2, page.keyboard.up)
            observe(3, page.keyboard.down)
            disconnected = time.monotonic()
            page.close()
            # A transport lost without a close packet has a 30 s idle timeout.
            while target(4) is None:
                assert time.monotonic() - disconnected < 38, 'no release on disconnect'
                time.sleep(0.1)
            record['release_observed_ms'] = round((time.monotonic() - disconnected) * 1000)
        elif mode == 'revoke':
            checked(node.delete(session))
            released = until(lambda: target(6), 'release on administrative termination')
            # Keep the old page alive while revocation takes effect. This checks
            # absence of further target effects, not wire-level packet rejection.
            page.keyboard.press('a')
            until(lambda: target(6, released + 6), 'no further old-page effect')
            record['old_page_no_effect'] = True
            # Reuse the exact admitted offer only in memory. A generic network
            # error or a timeout cannot stand in for node-side rejection.
            rejection = page.evaluate('''async ({offer, browser_certificate}) => {
                const {OzmaClient} = await import('/ui/setup-client/ozma_web.js');
                try {
                    const old = await OzmaClient.connect(document.createElement('canvas'),
                        JSON.stringify(offer), browser_certificate);
                    old.close();
                    return 'connected';
                } catch (error) {
                    return /^[a-z._]{1,40}$/.test(error.code) ? error.code : 'unknown';
                }
            }''', {'offer': started['offer'], 'browser_certificate': started['browser_certificate']})
            if rejection == 'transport.unavailable':
                # Closing the transport can race delivery of the Hello error.
                # Retain this as an explicitly inconclusive diagnostic.
                record['old_offer_probe'] = 'inconclusive: transport.unavailable'
                print('INCONCLUSIVE: revoked offer transport closed without a typed denial')
            else:
                assert rejection in ('session.invalid_state', 'session.not_ready', 'forbidden', 'token.invalid'), rejection
                record['old_offer_probe'] = rejection
            page.close()
        else:
            observe(8, page.keyboard.up)
            click('End session', '/' + sid + '/stop')
            page.close()
        def terminal():
            result = checked(node.get(session))
            if result['session']['state'] in ('ended', 'failed') and not result['setup']['owns_input']:
                return result['session']['state']

        deadline = time.monotonic() + 38
        while not (ended := terminal()):
            assert time.monotonic() < deadline, 'terminal session without focus'
            time.sleep(.2)
        record['terminal'] = ended
        if mode == 'disconnect':
            record['terminal_observed_ms'] = round((time.monotonic() - disconnected) * 1000)
        assert node.post(session + '/start').status_code == 409
        record['restart_ended_status'] = 409
        previous_id = sid
        (output / 'observations.json').write_text(json.dumps(report, indent=2) + '\n')
    if lifecycle:
        print('PASS: graceful, tab close, abrupt browser loss and ended Setup resume refusal')
    else:
        print('PASS: normal Setup, target and canvas, disconnect, termination, node restart, reapproval')


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('Assertions required')
    with sync_playwright() as pw, httpx.Client(base_url=CONTROLLER) as client, httpx.Client(
        base_url=NODE, headers={'Authorization': 'Bearer ' + os.environ['OZMA_API_TOKEN']},
    ) as node:
        auth = checked(client.post('/api/v1/auth/token', json={'username': 'viewer', 'password': os.environ['C4_PASSWORD']}))
        assert set(auth['scopes']) == {'read', 'write'}
        client.headers['Authorization'] = 'Bearer ' + auth['token']
        browser = pw.chromium.launch(executable_path=os.environ['C4_CHROMIUM'], headless=True)
        try:
            run(browser, client, node, Path(os.environ['C4_SETUP_UI']))
        finally:
            browser.close()
