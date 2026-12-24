# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Optional real browser cookie check. Never print browser or request data."""
import json
import os
import re
import sys
import time

from playwright.sync_api import sync_playwright


def check():
    # Python resolved user-site Playwright. Keep driver and browser state private.
    os.environ['HOME'] = os.environ['TMPDIR']
    spec = json.load(sys.stdin)
    port, path = spec['port'], spec['path']
    assert type(port) is int and 1024 <= port <= 65535
    assert re.fullmatch(r'/api/v1/media/offers/jellyfin%3A[0-9a-f]{32}/content', path)
    origin = f'http://127.0.0.1:{port}'
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True, args=[
            '--disable-gpu', '--disable-software-rasterizer', '--disable-accelerated-video-decode',
            '--disable-background-networking', '--no-proxy-server', '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        context = browser.new_context(service_workers='block')
        page = context.new_page()
        page.set_default_timeout(10000)

        def local_only(route):
            url = route.request.url
            if url == origin + '/fixture':
                route.fulfill(content_type='text/html', body='<!doctype html><title>fixture</title>')
            elif url in (origin + path, origin + path + '-ticket'):
                route.continue_()
            else:
                route.abort()

        context.route('**/*', local_only)
        page.goto(origin + '/fixture')
        assert not context.cookies()
        before = time.time()
        result = page.evaluate('''async ({path, jwt}) => {
            const r = await fetch(path + '-ticket', {method:'POST', headers:{Authorization:'Bearer '+jwt}});
            return [r.status, r.headers.get('set-cookie'), await r.json()];
        }''', {'path': path, 'jwt': spec['jwt']})
        assert result == [200, None, {'content_url': path, 'expires_in': 300}]
        cookie, = context.cookies(origin + path)
        assert cookie['name'] == 'ozma_media_content' and cookie['value']
        assert cookie['domain'] == '127.0.0.1' and cookie['path'] == path
        assert cookie['httpOnly'] and not cookie['secure'] and cookie['sameSite'] == 'Strict'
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
        browser.close()


if __name__ == '__main__':
    try:
        check()
    except Exception as error:
        # Report only the failed check's line, never exception or browser text.
        sys.exit(error.__traceback__.tb_next.tb_lineno)
