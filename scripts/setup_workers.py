# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Synthetic Setup process regression. Run from repository root with PYTHONPATH=controller:.

Use a disposable build, private HOME/TMPDIR and an isolated loopback network.
Modes: api (no UI), baseline (observe UI), fixed (assert corrected guidance).
No real node, login, approval or session start. Requires v3's unit test fixtures.
"""
import asyncio
import datetime as dt
import json
import os
import select
import socket
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import httpx
from tests.unit.controller.test_setup_admission import ACCEPT, BASE, CHOICES, NODE_ID, NativeNode, _build_app

HOST = '127.0.0.1'
SETUP = '/api/v1/sessions/setup'


def controller(fd, node_port, directory):
    import mesh_network
    import uvicorn
    mesh_network.CONFIG_PATH = Path(directory) / 'mesh.json'
    app, state = _build_app(int(node_port), Path(directory))
    assert getattr(state, 'core_node_http', None) is None

    class Server(uvicorn.Server):
        async def startup(self, sockets=None):
            await super().startup(sockets=sockets)
            print('ready', flush=True)

    config = uvicorn.Config(app, lifespan='off', access_log=False, log_level='error')
    Server(config).run(sockets=[socket.socket(fileno=int(fd))])


class Worker:
    def __init__(self, name, node_port, root):
        self.name, self.node_port = name, node_port
        self.directory = root / name
        self.directory.mkdir()
        self.sock = socket.socket()
        self.sock.bind((HOST, 0))
        self.url = 'http://%s:%d' % self.sock.getsockname()
        self.proc = None

    def launch(self):
        fd = self.sock.fileno()
        self.proc = subprocess.Popen([
            sys.executable, __file__, 'worker', str(fd), str(self.node_port), str(self.directory),
        ], pass_fds=(fd,), stdout=subprocess.PIPE, env=dict(os.environ, HOME=str(self.directory),
            XDG_CONFIG_HOME=str(self.directory / 'config'), XDG_DATA_HOME=str(self.directory / 'data')))
        assert select.select([self.proc.stdout], [], [], 30)[0], 'worker startup timeout'
        assert self.proc.stdout.readline().strip() == b'ready', 'worker startup failed'
        print('controller', self.name, 'pid', self.proc.pid, 'ready')

    def restart(self):
        previous = self.proc.pid
        self.stop()
        self.launch()
        assert previous != self.proc.pid

    def stop(self):
        if self.proc:
            self.proc.kill()
            self.proc.wait(timeout=10)
            self.proc.stdout.close()

    def close(self):
        self.stop()
        self.sock.close()

    def post(self, path, body):
        return httpx.post(self.url + path, json=body, trust_env=False, timeout=10)


class Recorder:
    """Real HTTP boundary around the pending-only simulator; lock models atomic lookup."""
    def __init__(self):
        self.model = NativeNode()
        self.lock = threading.Lock()
        self.drop = False
        self.ttl = 120
        self.barrier = None
        self.stall = None
        self.errors = []
        self.reads = 0

    def handler(self):
        recorder = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def serve(self):
                try:
                    assert self.path == SETUP and not self.headers.get('Authorization')
                    body = self.rfile.read(int(self.headers.get('Content-Length', '0')))
                    response = recorder.record(self.command, body)
                    if response is None:  # sever the connection AFTER recording admission
                        self.connection.shutdown(socket.SHUT_RDWR)
                        return
                    self.send_response(response.status_code)
                    self.send_header('Content-Type', 'application/json')
                    self.send_header('Content-Length', str(len(response.content)))
                    self.end_headers()
                    self.wfile.write(response.content)
                except Exception as exc:
                    recorder.errors.append(repr(exc))
                    self.send_error(500)

            do_GET = do_POST = serve
        return Handler

    def record(self, method, body):
        if method == 'POST' and self.barrier:
            self.barrier.wait(timeout=3)
        with self.lock:
            now = dt.datetime.now(dt.timezone.utc)
            if method == 'GET':
                self.reads += 1
                self.model.now = now
                payload = asyncio.run(self.model.request(NODE_ID, method, SETUP, body=None)).json()
                payload['observation']['max_age_seconds'] = self.ttl
                return httpx.Response(200, json=payload)
            request = json.loads(body)
            assert set(request) == {'spec', 'admission'}
            assert request['spec']['privacy'] == {'consent': 'always', 'indicate': True}
            assert request['admission']['alternative_id'] == ACCEPT['alternative_id']
            plan = request['admission']['plan']
            assert dt.datetime.fromisoformat(plan['expires_at']) > now
            result = asyncio.run(self.model.request(NODE_ID, method, SETUP, body=body))
            if self.stall:
                entered, release = self.stall
                entered.set()
                assert release.wait(timeout=3)
            if self.drop:
                self.drop = False
                return None
            return result

    def mark(self):
        return len(self.model.posts), len(self.model.created)

    def check(self, label, before, expected, statuses):
        delta = tuple(x - y for x, y in zip(self.mark(), before))
        assert not self.errors, self.errors
        assert delta == expected, (label, delta, expected)
        assert len(self.model.sessions) == len(self.model.created) == len(set(self.model.created))
        assert all(v['state'] in ('pending_consent', 'rejected', 'timed_out') for v in self.model.sessions.values())
        print(label, 'HTTP', statuses, 'node POSTs / new records', delta)


def preview(worker):
    res = worker.post(BASE, CHOICES)
    assert res.status_code == 200, res.status_code
    plan = res.json()['plan']
    return f"{BASE}/{plan['plan_id']}/accept", dt.datetime.fromisoformat(plan['expires_at'])


def uncertain(reply, status):
    assert reply.status_code == status, reply.status_code
    item, = reply.json()['details']['residuals']
    assert 'unknown' in item['reason'] and 'original target operator' in item['recourse']
    assert 'expire' in item['recourse'] and 'If unsure, stop here' in item['recourse']
    assert ('Retry only the same plan' in item['recourse']) == (status == 502)


def after(deadline):
    # Cross the actual controller clock boundary, without modifying any system clock.
    delay = deadline.timestamp() - time.time()
    assert delay < 5
    threading.Event().wait(max(0, delay) + 0.05)


def api_cases(a, b, node):
    start = node.mark()
    path, _ = preview(a)
    uncertain(b.post(path, ACCEPT), 409)
    node.check('A preview / B accept', start, (0, 0), [409])

    start = node.mark()
    forbidden = a.post(path, {**ACCEPT, 'plan_id': path.split('/')[-2]})
    assert forbidden.status_code == 400
    uncertain(a.post(path, {'alternative_id': 'other'}), 409)
    node.check('changed payload / alternative rejected', start, (0, 0), [400, 409])

    start = node.mark()
    path, _ = preview(a)
    node.drop = True
    uncertain(a.post(path, ACCEPT), 502)
    key = path.split('/')[-2]
    assert node.model.sessions[key]['state'] == 'pending_consent'
    a.restart()
    uncertain(a.post(path, ACCEPT), 409)
    uncertain(b.post(path, ACCEPT), 409)
    node.check('drop / kill / restart A / B', start, (1, 1), [502, 409, 409])

    start = node.mark()
    path, _ = preview(a)
    node.drop = True
    uncertain(a.post(path, ACCEPT), 502)
    reply = a.post(path, ACCEPT)
    assert reply.status_code == 201 and reply.json()['session']['state'] == 'pending_consent'
    key = path.split('/')[-2]
    assert reply.json()['session'] == node.model.sessions[key]
    node.model.sessions[key]['state'] = 'rejected'  # operator denial never creates a new request
    denied = a.post(path, ACCEPT)
    assert denied.status_code == 201 and denied.json()['session']['state'] == 'rejected'
    assert len(set(node.model.posts[-3:])) == 1
    node.check('identical retry / terminal replay', start, (3, 1), [502, 201, 201])

    node.ttl = 1
    start = node.mark()
    path, deadline = preview(a)
    after(deadline)
    uncertain(a.post(path, ACCEPT), 409)
    node.check('expired before submission', start, (0, 0), [409])
    start = node.mark()
    path, deadline = preview(a)
    node.drop = True
    uncertain(a.post(path, ACCEPT), 502)
    after(deadline)
    uncertain(a.post(path, ACCEPT), 409)
    node.check('lost / real expiry', start, (1, 1), [502, 409])
    node.ttl = 120

    start = node.mark()
    path, _ = preview(a)
    with ThreadPoolExecutor(4) as pool:
        # A worker-local miss can race a request already received by the node.
        entered, release = node.stall = threading.Event(), threading.Event()
        node.drop = True
        in_flight = pool.submit(a.post, path, ACCEPT)
        try:
            assert entered.wait(timeout=3)
            uncertain(b.post(path, ACCEPT), 409)
            assert not in_flight.done()
            assert node.model.sessions[path.split('/')[-2]]['state'] == 'pending_consent'
        finally:
            release.set()
        uncertain(in_flight.result(timeout=5), 502)
        node.stall = None
        node.check('B miss during A admission / dropped A reply', start, (1, 1), [409, 502])

        start = node.mark()
        path, _ = preview(a)
        node.barrier = threading.Barrier(2)
        node.drop = True
        replies = list(pool.map(lambda w: w.post(path, ACCEPT), [a, b, a, b]))
        node.barrier = None
        statuses = [r.status_code for r in replies]
        assert sorted(statuses[::2]) == [201, 502] and statuses[1::2] == [409, 409]
        for r in replies:
            if r.status_code != 201:
                uncertain(r, r.status_code)
        assert node.model.posts[-1] == node.model.posts[-2]
        node.check('concurrent A/B same plan, one dropped reply', start, (2, 1), statuses)

        start = node.mark()
        pa, pb = [result[0] for result in pool.map(preview, (a, b))]
        assert pa != pb
        node.barrier = threading.Barrier(2)
        replies = list(pool.map(lambda w, p: w.post(p, ACCEPT), [a, b], [pa, pb]))
        node.barrier = None
        assert [r.status_code for r in replies] == [201, 201]
        assert len({r.json()['session']['id'] for r in replies}) == 2
        node.check('distinct concurrent previews (simulator)', start, (2, 2), [201, 201])


def browser_cases(a, b, node, mode):
    from playwright.sync_api import expect, sync_playwright

    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=os.environ['C4_CHROMIUM'], args=['--disable-gpu'])
        for case in ['other-worker', 'restart', 'identical', 'expiry']:
            start = node.mark()
            node.ttl = 3 if case == 'expiry' else 120
            node.drop = case != 'other-worker'
            page = browser.new_page(service_workers='block')
            page.set_default_timeout(7000)
            errors, calls, statuses = [], [], []
            page.on('pageerror', lambda e: errors.append(str(e)))

            def route(r):
                req = r.request
                path = req.url.removeprefix(a.url)
                if req.method == 'GET' and req.url.startswith('https://fonts.googleapis.com/'):
                    return r.fulfill(content_type='text/css', body='')
                if req.method == 'GET' and path.startswith('/ui/'):
                    return r.continue_()
                if req.method == 'POST' and (path == BASE or (path.startswith(BASE + '/') and path.endswith('/accept'))):
                    owner = b if case == 'other-worker' and path != BASE else a
                    calls.append((path, req.post_data_json))
                    result = owner.post(path, req.post_data_json)
                    statuses.append(result.status_code)
                    return r.fulfill(status=result.status_code, content_type='application/json', body=result.content)
                if req.method != 'GET' or not path.startswith('/'):
                    errors.append('unexpected request ' + req.method + ' ' + path)
                    return r.abort()
                if path == '/api/v1/users/me':
                    return r.fulfill(json={'auth_enabled': False, 'display_name': 'Synthetic', 'role': 'member'})
                if path == '/api/v1/graph/devices':
                    return r.fulfill(json={'devices': [{'id': 'node:' + NODE_ID, 'name': 'Desk', 'type': 'node'}]})
                return r.fulfill(json={})

            page.route('**/*', route)
            page.goto(a.url + '/ui/setup')
            button = lambda name: page.get_by_role('button', name=name, exact=True)
            check = button('Check if Ozma can do this')
            accept = button('Accept plan and request access')
            retry = button('Retry same plan')
            alert = page.get_by_role('alert').filter(has_text=NODE_ID)
            check.click()
            accept.dblclick()
            expect(alert).to_be_visible()
            expect(check).to_be_disabled()
            expect(accept).to_be_disabled()
            assert len(calls) == 2 and calls[1][1] == ACCEPT
            assert statuses == [200, 409 if case == 'other-worker' else 502]
            key = calls[1][0].split('/')[-2]
            if case == 'other-worker':
                assert key not in node.model.sessions
            else:
                assert node.model.sessions[key]['state'] == 'pending_consent'
                expect(retry).to_be_enabled()
                print(case, 'initial recourse:', alert.inner_text().replace('\n', ' '))
                if case == 'restart':
                    a.restart()
                if case != 'expiry':
                    retry.dblclick()
                    if case == 'identical':
                        expect(button('Refresh approval status')).to_be_enabled()
                        assert node.model.posts[-1] == node.model.posts[-2]
                        expect(alert).to_have_count(0)
                        review = page.locator('section[aria-labelledby="review-heading"]').inner_text()
                        print('pending receipt missing permissions, UI denies confirmation:',
                              'No session request has been confirmed.' in review)
                        if mode == 'fixed':
                            assert 'No session request has been confirmed.' not in review
                    else:
                        expect(alert).to_contain_text('unavailable')
                    assert calls[1] == calls[2] and len(calls) == 3
                    assert statuses[-1] == (409 if case == 'restart' else 201)
            if case == 'expiry':
                resolve = button('I verified the request is resolved')
                expect(resolve).to_be_enabled(timeout=6000)
                expect(check).to_be_disabled()
                expect(retry).to_have_count(0)
                print('expiry recourse:', alert.inner_text().replace('\n', ' '))
                node.model.sessions[key]['state'] = 'timed_out'  # simulated operator check
                resolve.click()
                expect(check).to_be_enabled()
                expect(accept).to_be_disabled()
                assert len(calls) == 2
            else:
                expect(retry).to_have_count(0)
                expect(check).to_be_disabled()
                if case != 'identical':
                    text = alert.inner_text().replace('\n', ' ')
                    print(case, 'recourse:', text)
                    preview_text = page.locator('section[aria-labelledby="preview-heading"]').inner_text()
                    print(case, 'preview guidance:', preview_text.splitlines()[-1])
                    assert 'deny it if pending' in text and 'If unsure, stop here' in text
                    if mode == 'fixed':
                        assert 'approved request' not in text and 'controller' in text.lower()
                        assert 'approval' in text.lower()
                        assert 'Wait for confirmation' not in preview_text
                page.reload()
                expect(alert).to_be_visible()
                expect(check).to_be_disabled()
                expect(retry).to_have_count(0)
                expect(button('Refresh approval status')).to_have_count(0)
            expect(button('Start approved session')).to_have_count(0)
            assert not errors, errors
            assert len(calls) == (3 if case in ('identical', 'restart') else 2)
            expected = {'other-worker': (0, 0), 'identical': (2, 1)}.get(case, (1, 1))
            node.check('browser ' + case, start, expected, statuses)
            page.close()
        browser.close()


@contextmanager
def cluster():
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        node = Recorder()
        server = stack.enter_context(ThreadingHTTPServer((HOST, 0), node.handler()))
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        stack.callback(thread.join)
        stack.callback(server.shutdown)
        workers = [Worker(name, server.server_port, root) for name in ('A', 'B')]
        for worker in workers:
            stack.callback(worker.close)
            worker.launch()
        assert workers[0].proc.pid != workers[1].proc.pid
        assert workers[0].url != workers[1].url
        yield workers[0], workers[1], node
        assert not node.errors, node.errors


if __name__ == '__main__':
    if not __debug__ or socket.if_nameindex() != [(1, 'lo')]:
        raise SystemExit('requires assertions enabled and isolated loopback namespace')
    mode = sys.argv[1]
    if mode == 'worker':
        controller(*sys.argv[2:])
    else:
        assert mode in ('api', 'baseline', 'fixed')
        with cluster() as (a, b, node):
            api_cases(a, b, node)
            if mode != 'api':
                browser_cases(a, b, node, mode)
            print('PASS', mode, 'observations', node.reads, 'posts / records', node.mark())
