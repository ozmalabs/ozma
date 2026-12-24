# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional real browser cookie check. Never print browser or request data."""
import base64
from contextlib import ExitStack
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import re
import ssl
import subprocess
import sys
import tempfile
from threading import Thread
import time

from playwright.sync_api import sync_playwright


HOST = 'media.ozma.test'


def endpoints(stack, port, path):
    """Private TLS relay and plaintext witness on the same hostname."""
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    with tempfile.TemporaryDirectory() as directory:
        key, cert = directory + '/key.pem', directory + '/cert.pem'
        subprocess.run(['/usr/bin/openssl', 'req', '-x509', '-newkey', 'ec',
                        '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-days', '1',
                        '-subj', '/CN=' + HOST, '-addext', 'subjectAltName=DNS:' + HOST,
                        '-keyout', key, '-out', cert], check=True, capture_output=True)
        tls.load_cert_chain(cert, key)
        pem = subprocess.check_output(['/usr/bin/openssl', 'x509', '-in', cert, '-pubkey', '-noout'])
        der = subprocess.check_output(['/usr/bin/openssl', 'pkey', '-pubin', '-outform', 'DER'], input=pem)
        pin = base64.b64encode(hashlib.sha256(der).digest()).decode('ascii')

    class Handler(BaseHTTPRequestHandler):
        timeout = 10

        def log_message(self, *args):
            pass

        def dispatch(self):
            target = path if self.command == 'GET' else path + '-ticket'
            if self.headers.get('Host') != f'{HOST}:{self.server.server_port}':
                return self.send_error(404)
            if self.command == 'GET' and self.path == '/fixture':
                self.send_response(200)
                self.send_header('Content-Type', 'text/html')
                self.end_headers()
                self.wfile.write(b'<!doctype html><title>fixture</title>')
                return
            if self.path != target:
                return self.send_error(404)
            if not isinstance(self.connection, ssl.SSLSocket):
                # Only the non-Secure control may reach this wire. Never relay it.
                ok = (self.command == 'GET' and self.headers.get_all('Cookie') == ['control=present']
                      and 'Authorization' not in self.headers and self.headers.get('Range') == 'bytes=5-20')
                self.send_response(204 if ok else 403)
                self.end_headers()
                return
            upstream = HTTPConnection('127.0.0.1', port, timeout=10)
            try:
                headers = {k: self.headers[k] for k in ('Cookie', 'Authorization', 'Range') if k in self.headers}
                upstream.request(self.command, target, headers=headers)
                response = upstream.getresponse()
                body = response.read(16385)
                assert len(body) <= 16384
                self.send_response(response.status)
                for name, value in response.getheaders():
                    if name.lower() in ('set-cookie', 'content-type', 'content-range', 'cache-control'):
                        self.send_header(name, value)
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            finally:
                upstream.close()

        do_GET = do_POST = dispatch

    def listen(secure):
        server = stack.enter_context(ThreadingHTTPServer(('127.0.0.1', 0), Handler))
        if secure:
            server.socket = tls.wrap_socket(server.socket, server_side=True)
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        stack.callback(thread.join)
        stack.callback(server.shutdown)
        return f"{'https' if secure else 'http'}://{HOST}:{server.server_port}"

    return listen(True), listen(False), pin


def check():
    # Python resolved user-site Playwright. Keep driver and browser state private.
    os.environ['HOME'] = os.environ['TMPDIR']
    spec = json.load(sys.stdin)
    port, path = spec['port'], spec['path']
    assert type(port) is int and 1024 <= port <= 65535
    assert re.fullmatch(r'/api/v1/media/offers/jellyfin%3A[0-9a-f]{32}/content', path)
    origin = f'http://127.0.0.1:{port}'
    with ExitStack() as stack, sync_playwright() as pw:
        secure = spec['https']
        downgrade = None
        flags = []
        rules = 'MAP * ~NOTFOUND, EXCLUDE 127.0.0.1'
        if secure:
            origin, downgrade, pin = endpoints(stack, port, path)
            flags.append('--ignore-certificate-errors-spki-list=' + pin)
            rules = f'MAP {HOST} 127.0.0.1, MAP * ~NOTFOUND'
        browser = pw.chromium.launch(headless=True, args=[
            '--disable-gpu', '--disable-software-rasterizer', '--disable-accelerated-video-decode',
            '--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=' + rules, *flags,
        ])
        context = browser.new_context(service_workers='block')
        page = context.new_page()
        page.set_default_timeout(10000)

        def local_only(route):
            url = route.request.url
            if not secure and url == origin + '/fixture':
                route.fulfill(content_type='text/html', body='<!doctype html><title>fixture</title>')
            elif secure and url in (origin + '/fixture', downgrade + '/fixture'):
                route.continue_()
            elif url in (origin + path, origin + path + '-ticket') or (downgrade and url == downgrade + path):
                route.continue_()
            else:
                route.abort()

        context.route('**/*', local_only)
        page.goto(origin + '/fixture')
        assert page.evaluate('window.isSecureContext')
        assert not context.cookies()
        before = time.time()
        result = page.evaluate('''async ({path, jwt}) => {
            const r = await fetch(path + '-ticket', {method:'POST', headers:{Authorization:'Bearer '+jwt}});
            return [r.status, r.headers.get('set-cookie'), await r.json()];
        }''', {'path': path, 'jwt': spec['jwt']})
        assert result == [200, None, {'content_url': path, 'expires_in': 300}]
        cookie, = context.cookies(origin + path)
        assert cookie['name'] == 'ozma_media_content' and cookie['value']
        assert cookie['domain'] == (HOST if secure else '127.0.0.1') and cookie['path'] == path
        assert cookie['httpOnly'] and cookie['secure'] == secure and cookie['sameSite'] == 'Strict'
        assert before + 298 <= cookie['expires'] <= time.time() + 302
        # Playwright's URL filter uses a prefix match. Check the actual
        # Chromium request at the non-slash Path boundary instead.
        with page.expect_request(origin + path + '-ticket') as sibling:
            status = page.evaluate("async p => (await fetch(p + '-ticket', {method:'POST'})).status", path)
        assert status == 401 and 'cookie' not in sibling.value.all_headers()
        assert not context.cookies(origin + '/api/v1/media/offers/other/content')
        with page.expect_request(origin + path) as pending:
            result = page.evaluate('''async path => {
                const r = await fetch(path, {headers:{Range:'bytes=5-20'}});
                return [r.status, r.headers.get('content-range'), Array.from(new Uint8Array(await r.arrayBuffer()))];
            }''', path)
        headers = pending.value.all_headers()
        assert 'authorization' not in headers
        assert headers['cookie'] == cookie['name'] + '=' + cookie['value']
        assert result == [206, f"bytes 5-20/{spec['size']}", spec['expected']]
        if secure:
            page.goto(downgrade + '/fixture')
            assert not page.evaluate('window.isSecureContext')
            status = page.evaluate('''async path => {
                document.cookie = 'control=present; SameSite=Strict; Path=' + path;
                return (await fetch(path, {headers:{Range:'bytes=5-20'}})).status;
            }''', path)
            assert status == 204 and cookie in context.cookies(origin + path)
        browser.close()


if __name__ == '__main__':
    try:
        check()
    except Exception as error:
        # Report only the failed check's line, never exception or browser text.
        sys.exit(error.__traceback__.tb_next.tb_lineno)
