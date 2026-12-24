#!/usr/bin/env python3
"""Observe production media-cookie delivery in a disposable Chromium context."""

import asyncio
import logging
import os
from pathlib import Path
import socket
import sys
from tempfile import TemporaryDirectory

import pytest
import uvicorn
from playwright.async_api import async_playwright
from starlette.requests import Request
from starlette.responses import HTMLResponse, RedirectResponse, Response

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT), str(ROOT / 'controller')]
COOKIE = 'ozma_media_content'


def check(condition, label):
    if not condition:
        raise SystemExit(f'FAIL: {label}')


async def qualify(env, jwt, issuer, observer):
    # Initialize only the local catalog, leaving unrelated startup jobs disabled.
    from controller.media_catalog_runtime import configured_runtime

    env.app.state.media_catalog_runtime = configured_runtime()
    env.app.state.media_index = env.app.state.media_catalog_runtime[0]
    for sock in (issuer, observer):
        sock.bind(('127.0.0.1', 0))
    origin = f'http://127.0.0.1:{issuer.getsockname()[1]}'
    peer = f'http://127.0.0.1:{observer.getsockname()[1]}'
    alias = peer.replace('127.0.0.1', 'localhost')
    path = env.first.url
    cases = {
        'other-port': (peer + path, True),
        'other-host': (alias + path, False),
        'other-offer': (peer + env.second.url, False),
        'suffix': (peer + path + '-ticket', False),
        'descendant': (peer + path + '/child', True),
    }
    seen = []
    listening = asyncio.Event()
    ticket = None

    async def app(scope, receive, send):
        req = Request(scope)
        # Starlette's URL path is decoded; browser cookie matching uses %3A.
        url = str(req.url.replace(path=scope['raw_path'].decode('ascii')))
        value = req.cookies.get(COOKIE)
        if url != origin + '/favicon.ico':
            # Keep only presence/equality flags, never request headers or tokens.
            seen.append((url, value is not None, value is not None and value == ticket,
                         'authorization' in req.headers))
        if url == origin + '/':
            response = HTMLResponse('<!doctype html><title>Cookie check</title>')
        elif url in (origin + path, origin + path + '-ticket'):
            return await env.app(scope, receive, send)
        elif url.startswith(origin + path + '?redirect='):
            response = RedirectResponse(cases[req.query_params['redirect']][0], 302)
        else:
            response = Response('ok')
        await response(scope, receive, send)

    class Server(uvicorn.Server):
        async def startup(self, sockets=None):
            await super().startup(sockets=sockets)
            listening.set()

    server = Server(uvicorn.Config(
        app, interface='asgi3', lifespan='off', access_log=False, log_config=None,
        proxy_headers=False, ws='none',
    ))
    task = asyncio.create_task(server.serve(sockets=[issuer, observer]))
    try:
        async with async_playwright() as pw:
            browser = await pw.chromium.launch(args=[
                '--disable-background-networking', '--no-proxy-server',
                '--host-resolver-rules=EXCLUDE 127.0.0.1, MAP localhost 127.0.0.1, MAP * ~NOTFOUND',
            ])
            context = await browser.new_context(service_workers='block')
            blocked = []

            async def restrict(route):
                if route.request.url.startswith((origin + '/', peer + '/', alias + '/')):
                    await route.continue_()
                else:
                    blocked.append(True)
                    await route.abort()

            await context.route('**/*', restrict)
            page = await context.new_page()
            page.set_default_timeout(10000)
            await listening.wait()
            check(server.started, 'loopback server startup')
            await page.goto(origin + '/')
            seen.clear()
            issued = await page.evaluate('''async ([path, jwt]) => {
                const r = await fetch(path + '-ticket', {method: 'POST', redirect: 'error',
                    headers: {Authorization: 'Bearer ' + jwt}});
                return r.status === 200 && (await r.json()).content_url === path;
            }''', [path, jwt])
            check(issued and seen == [(origin + path + '-ticket', False, False, True)],
                  'authenticated content-ticket POST')
            cookies = [c for c in await context.cookies() if c['name'] == COOKIE]
            check(len(cookies) == 1, 'one media cookie')
            cookie = cookies[0]
            ticket = cookie['value']
            check(ticket and ticket != jwt and cookie['path'] == path and
                  cookie['domain'] == '127.0.0.1' and cookie['httpOnly'] and
                  cookie['sameSite'] == 'Strict', 'production cookie attributes')
            seen.clear()
            content = await page.evaluate('''async path => {
                const r = await fetch(path, {headers: {Range: 'bytes=0-3'}});
                return r.status === 206 ? Array.from(new Uint8Array(await r.arrayBuffer())) : [];
            }''', path)
            check(content == list(env.first.content[:4]) and
                  seen == [(origin + path, True, True, False)], 'cookie-only controller range')

            for label, (target, expected) in cases.items():
                for redirect in (False, True):
                    seen.clear()
                    source = origin + path + '?redirect=' + label
                    hops = [(source, True, True, False)] if redirect else []
                    hops.append((target, expected, expected, False))
                    await page.evaluate('''async url => {
                        await fetch(url, {credentials: 'include', mode: 'no-cors'});
                    }''', source if redirect else target)
                    check(seen == hops, label + (' redirect' if redirect else ' direct'))
            check(not blocked, 'loopback allowlist')
            await browser.close()
            print(f'PASS Chromium {browser.version}: range=206; direct+302: '
                  'cookie=other-port,descendant; absent=other-host,other-offer,suffix; '
                  'Authorization=issuance-only')
    finally:
        server.should_exit = True
        await task


def main():
    logging.disable(logging.CRITICAL)
    for name in list(os.environ):
        if name.startswith(('OZMA_', 'PW_', 'PWDEBUG', 'DEBUG', 'NODE_DEBUG')):
            del os.environ[name]
    from tests.unit.controller import test_content_ticket_binding as fixture

    with TemporaryDirectory() as root, pytest.MonkeyPatch.context() as patch:
        env = fixture._build_env(Path(root), patch,
                                 media_ticket_keypair=fixture.IdentityKeyPair.generate())
        jwt = fixture.create_jwt(env.keypair, ['read'], subject=fixture.USER_ID)
        with socket.socket() as issuer, socket.socket() as observer:
            asyncio.run(asyncio.wait_for(qualify(env, jwt, issuer, observer), timeout=45))


if __name__ == '__main__':
    try:
        main()
    except Exception as exc:
        # Browser exception messages may include evaluated arguments.
        raise SystemExit(f'FAIL: {type(exc).__name__} (details suppressed)') from None
