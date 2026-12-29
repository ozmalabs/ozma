"""Run with python3 tests/setup_recovery_browser.py from controller/ui. No server or login."""
import datetime as dt
import os
import subprocess
import unittest
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


class SetupRecovery(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.script = subprocess.check_output([
            'node_modules/.bin/esbuild', '--bundle', '--loader=tsx', '--format=esm', '--jsx=automatic',
            '--define:import.meta.env.BASE_URL="/ui/"',
        ], cwd=Path(__file__).resolve().parents[1], input=b'''
            import {createRoot} from 'react-dom/client'
            import SetupPage from './src/pages/SetupPage'
            createRoot(document.getElementById('root')).render(<SetupPage/>)
        ''')
        cls.pw = sync_playwright().start()
        cls.browser = cls.pw.chromium.launch(executable_path=os.getenv('C4_CHROMIUM'), args=['--disable-gpu'])

    @classmethod
    def tearDownClass(cls):
        cls.browser.close()
        cls.pw.stop()

    def setUp(self):
        self.page = self.browser.new_page(service_workers='block')
        self.addCleanup(self.page.close)
        self.page.set_default_timeout(3000)
        self.page.route('**/*', self.respond)
        self.errors, self.posts, self.replies = [], [], []
        self.page.on('pageerror', lambda e: self.errors.append(str(e)))
        self.now = dt.datetime(2026, 12, 25, tzinfo=dt.timezone.utc)
        self.page.clock.install(time=self.now)
        self.page.clock.pause_at(self.now + dt.timedelta(seconds=1))
        self.page.goto('https://setup.invalid/ui/setup')
        self.assertEqual(self.errors, [])
        self.check = self.button('Check if Ozma can do this')
        self.accept = self.button('Accept plan and request access')
        self.retry = self.button('Retry same plan')
        self.check.click()
        expect(self.accept).to_be_enabled()

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def button(self, name):
        return self.page.get_by_role('button', name=name, exact=True)

    def respond(self, route):
        req = route.request
        path = req.url.removeprefix('https://setup.invalid')
        if path == '/ui/setup':
            return route.fulfill(content_type='text/html', body='<div id="root"></div><script type="module" src="/test.js"></script>')
        if path == '/test.js':
            return route.fulfill(content_type='text/javascript', body=self.script)
        if path == '/api/v1/graph/devices':
            return route.fulfill(json={'devices': [{'id': 'node:' + n, 'name': n, 'type': 'node'} for n in ['Desk', 'Other']]})
        if path in ('/api/v1/scenarios', '/api/v1/routing/intents'):
            return route.fulfill(json={})
        if req.method == 'POST':
            self.posts.append((path, req.post_data_json))
            if path == '/api/v1/nodes/Desk/setup-plans':
                i = len(self.posts)
                return route.fulfill(json={'capture_name': 'Synthetic', 'browser': True, 'plan': {
                    'plan_id': f'p{i}', 'request_id': f'r{i}', 'scope': 'test', 'required_grants': ['view', 'control'],
                    'requirements': [], 'expires_at': (self.now + dt.timedelta(seconds=i * 60)).isoformat(),
                    'alternatives': [{'id': 'direct', 'target': {'resource_id': 'Desk'}}],
                }})
            if path == '/api/v1/nodes/Desk/setup-plans/p1/accept' and self.replies:
                result = self.replies.pop(0)
                if result == 'lost':
                    return route.abort()
                if result == 'hold':
                    self.held = route
                    return
                status, payload = result
                return route.fulfill(status=status, json=payload)
            if path == '/api/v1/nodes/Desk/sessions/s1/stop' and getattr(self, 'lose_stop', False):
                return route.abort()
        self.errors.append(path)
        route.abort()

    def test_experimental_frame_rate_requires_explicit_choice(self):
        self.assertEqual(self.posts[0][1]['quality']['max_fps'], 30)
        self.page.get_by_role('button', name='Fine-tune').click()
        motion = self.page.get_by_role('combobox', name='Motion smoothness')
        expect(motion).to_have_value('30')
        motion.select_option('60')
        expect(self.page.get_by_text('60 fps is experimental.', exact=False)).to_be_visible()
        expect(self.accept).to_be_disabled()
        self.check.click()
        expect(self.accept).to_be_enabled()
        self.assertEqual(self.posts[-1][1]['quality']['max_fps'], 60)

    def test_expired_preview(self):
        self.page.clock.fast_forward(60000)
        expect(self.accept).to_be_disabled(timeout=1000)
        expect(self.page.get_by_text('This preview expired.', exact=False)).to_be_visible()
        self.check.click()
        expect(self.accept).to_be_enabled()
        self.assertEqual([path.split('/')[-1] for path, _ in self.posts], ['setup-plans'] * 2)

    def test_forgotten(self):
        self.replies = [(409, {'details': {'residuals': [{'requirement': 'plan',
            'reason': 'This plan is unavailable, expired or does not match the approved request. The outcome of any earlier attempt is unknown.',
            'recourse': 'Check the original target.'}]}})]
        self.accept.click()
        expect(self.page.get_by_text('This plan is unavailable.', exact=False)).to_be_visible()
        alert = self.page.get_by_role('alert')
        expect(alert).to_contain_text('does not confirm approval')
        expect(alert).not_to_contain_text('approved request')
        expect(self.page.get_by_text('will not check this request automatically', exact=False)).to_be_visible()
        expect(self.check).to_be_disabled(timeout=1000)
        expect(self.accept).to_be_disabled()
        expect(self.retry).to_have_count(0)
        self.page.reload()
        expect(self.check).to_be_disabled()
        self.page.clock.fast_forward(60000)
        expect(self.check).to_be_disabled()
        self.button('I verified the request is resolved').click()
        expect(self.check).to_be_enabled()
        expect(self.accept).to_be_disabled()
        self.assertEqual(len(self.posts), 2)

    def test_specific_plan_refusal_is_preserved(self):
        self.replies = [(409, {'details': {'residuals': [{'requirement': 'plan',
            'reason': 'Setup plan expired before admission.'}]}})]
        self.accept.click()
        alert = self.page.get_by_role('alert')
        expect(alert).to_contain_text('Setup plan expired before admission.')
        expect(alert).not_to_contain_text('restart')
        expect(self.retry).to_have_count(0)
        expect(self.check).to_be_disabled()

    def test_lost_then_refused(self):
        self.replies = ['lost', (403, {'error': 'Refused'})]
        self.accept.click()
        expect(self.retry).to_be_enabled(timeout=1000)
        expect(self.check).to_be_disabled()
        target = self.page.locator('select:has(option[value="node:Other"])').first
        target.select_option('node:Other')
        expect(self.check).to_be_disabled()
        expect(self.page.get_by_role('alert')).to_contain_text('Desk')
        expect(self.retry).to_have_count(0)
        target.select_option('node:Desk')
        self.retry.dblclick()
        expect(self.page.get_by_role('alert')).to_contain_text('Refused')
        expect(self.check).to_be_disabled()
        expect(self.retry).to_have_count(0)
        self.assertEqual(self.posts[1:], [('/api/v1/nodes/Desk/setup-plans/p1/accept', {'alternative_id': 'direct'})] * 2)

    @staticmethod
    def pending():
        quality = {'max_fps': 30, 'max_bitrate_kbps': 2000}
        return {'session': {'id': 's1', 'state': 'pending_consent'},
                'setup': {'feedback': {'request_id': 'r1', 'plan_id': 'p1', 'alternative_id': 'direct',
                                       'session_id': 's1', 'session_state': 'pending_consent'}},
                'quality': {'requested': quality, 'effective': quality}}

    def test_unknown_then_confirmed_pending(self):
        self.replies = [(502, {'details': {'residuals': [{'requirement': 'target', 'reason': 'Setup admission is unknown.'}]}}),
                        (201, self.pending())]
        self.accept.click()
        expect(self.retry).to_be_enabled()
        self.assertEqual(len(self.posts), 2)
        self.retry.click()
        expect(self.button('Refresh approval status')).to_be_enabled(timeout=1000)
        expect(self.page.get_by_text('The target did not report permissions for this request.')).to_be_visible()
        expect(self.page.get_by_text('No session request has been confirmed.')).to_have_count(0)
        expect(self.button('Start approved session')).to_have_count(0)
        expect(self.accept).to_be_disabled()
        expect(self.page.get_by_role('alert')).to_have_count(0)
        marker = self.page.evaluate('JSON.parse(sessionStorage.getItem("ozma_setup_unconfirmed"))')
        self.assertEqual(marker, {'target': 'Desk', 'expires': int(self.now.timestamp() + 60) * 1000})
        self.assertEqual(self.posts[1:], [('/api/v1/nodes/Desk/setup-plans/p1/accept', {'alternative_id': 'direct'})] * 2)
        self.page.reload()
        expect(self.page.get_by_role('alert')).to_contain_text('Desk', timeout=1000)
        expect(self.check).to_be_disabled()
        expect(self.retry).to_have_count(0)
        expect(self.button('Refresh approval status')).to_have_count(0)
        expect(self.button('Start approved session')).to_have_count(0)
        self.page.clock.fast_forward(61000)
        expect(self.check).to_be_disabled()
        self.button('I verified the request is resolved').click()
        expect(self.check).to_be_enabled()
        expect(self.accept).to_be_disabled()
        self.assertEqual(len(self.posts), 3)

    def test_delayed_accept_and_explicit_end(self):
        self.replies = ['hold']
        with self.page.expect_request('**/accept'):
            self.accept.click()
        self.page.locator('select:has(option[value="node:Other"])').first.select_option('node:Other')
        review = self.page.locator('section[aria-labelledby="review-heading"]')
        expect(review).to_contain_text('Desk', timeout=1000)
        self.held.fulfill(status=201, json=self.pending())
        expect(self.button('Refresh approval status')).to_be_enabled()
        expect(review).to_contain_text('Request target: Desk')
        expect(self.check).to_be_disabled()
        self.page.route('**/Desk/sessions/s1/stop', lambda r: r.fulfill(json={'session': {'id': 's1', 'state': 'ended'}}))
        self.button('End session').click()
        expect(review).to_contain_text('The session was ended')
        expect(self.check).to_be_enabled()
        self.page.reload()
        expect(self.check).to_be_enabled()
        expect(self.page.get_by_role('alert')).to_have_count(0)

    def test_unresolved_explicit_end_then_rejection(self):
        self.replies = [(201, self.pending())]
        self.accept.click()
        self.page.route('**/Desk/sessions/s1/stop', lambda r: r.fulfill(json={'session': {'id': 's2', 'state': 'ended'}}))
        self.button('End session').click()
        expect(self.page.get_by_text('did not confirm', exact=False)).to_be_visible(timeout=1000)
        expect(self.button('End session')).to_be_enabled()
        expect(self.check).to_be_disabled()
        self.page.route('**/Desk/sessions/s1', lambda r: r.fulfill(json={'session': {'id': 's1', 'state': 'rejected'}}))
        self.button('Refresh approval status').click()
        expect(self.check).to_be_enabled()
        self.page.reload()
        expect(self.check).to_be_enabled()

    def quality_cleanup(self, receipt):
        request = self.pending()
        del request['quality']
        self.replies = [(201, request)]
        self.page.route('**/Desk/sessions/s1/stop', lambda r: r.fulfill(json=receipt))
        self.accept.click()

    def test_pending_quality_cleanup(self):
        self.quality_cleanup(self.pending())
        expect(self.page.get_by_role('alert')).to_contain_text('video-quality', timeout=1000)
        expect(self.page.get_by_text('Ozma ended this request', exact=False)).to_have_count(0)
        expect(self.check).to_be_disabled()
        expect(self.retry).to_have_count(0)
        self.page.reload()
        expect(self.check).to_be_disabled()

    def test_wrong_session_quality_cleanup(self):
        self.quality_cleanup({'session': {'id': 's2', 'state': 'ended'}})
        expect(self.page.get_by_role('alert')).to_contain_text('video-quality', timeout=1000)
        expect(self.check).to_be_disabled()

    def test_confirmed_quality_cleanup(self):
        self.quality_cleanup({'session': {'id': 's1', 'state': 'ended'}})
        expect(self.page.get_by_text('Ozma ended this request', exact=False)).to_be_visible()
        expect(self.check).to_be_enabled()
        self.page.reload()
        expect(self.check).to_be_enabled()

    def test_mismatched_feedback_then_lost(self):
        unrelated = self.pending()
        unrelated['setup']['feedback']['request_id'] = 'p1'
        self.replies = [(201, unrelated), 'lost']
        self.accept.click()
        expect(self.retry).to_be_enabled()
        expect(self.button('Refresh approval status')).to_have_count(0)
        self.retry.click()
        expect(self.page.get_by_role('alert')).to_contain_text('unconfirmed')
        expect(self.retry).to_have_count(0)
        expect(self.check).to_be_disabled()
        self.assertEqual(len(self.posts), 3)

    def test_expiry_in_flight(self):
        self.replies = ['hold']
        with self.page.expect_request('**/accept'):
            self.accept.dblclick()
        self.page.clock.fast_forward(61000)
        expect(self.check).to_be_disabled()
        expect(self.button('I verified the request is resolved')).to_have_count(0)
        marker = self.page.evaluate('JSON.parse(sessionStorage.getItem("ozma_setup_unconfirmed"))')
        self.assertEqual(set(marker), {'target', 'expires'})
        self.held.abort()
        expect(self.button('I verified the request is resolved')).to_be_enabled()
        expect(self.retry).to_have_count(0)
        expect(self.check).to_be_disabled()
        self.assertEqual(len(self.posts), 2)

    def test_expiry_before_timer_runs(self):
        self.page.clock.set_system_time(self.now + dt.timedelta(seconds=60))
        self.accept.click()
        expect(self.accept).to_be_disabled()
        self.assertEqual(len(self.posts), 1)

    def test_unknown_stop_after_quality_mismatch(self):
        pending = self.pending()
        del pending['quality']
        self.lose_stop = True
        self.replies = [(201, pending)]
        self.accept.click()
        expect(self.page.get_by_role('alert')).to_contain_text('video-quality')
        expect(self.retry).to_have_count(0)
        expect(self.check).to_be_disabled()
        self.assertEqual([p.split('/')[-1] for p, _ in self.posts], ['setup-plans', 'accept', 'stop'])

    def test_retry_expires_while_waiting_for_user(self):
        self.replies = ['lost']
        self.accept.click()
        expect(self.retry).to_be_enabled()
        self.page.clock.fast_forward(60000)
        expect(self.retry).to_have_count(0)
        expect(self.check).to_be_disabled()
        expect(self.button('I verified the request is resolved')).to_be_enabled()
        self.assertEqual(len(self.posts), 2)


if __name__ == '__main__':
    unittest.main(verbosity=2)
