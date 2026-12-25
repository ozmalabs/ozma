# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Private HTTP/1.1 admission fixture. Control is exclusively over inherited pipes."""
import asyncio
import json
import os
from pathlib import Path
import re
import socket
import sys

import httpx
from starlette.requests import Request
from starlette.responses import Response
import uvicorn

root = Path.cwd()
assert not sys.flags.optimize and re.fullmatch(r'ozma-post-\d+-\d+', root.name)
assert root.stat().st_uid == os.getuid() and root.stat().st_mode & 0o077 == 0
assert (root / 'private/owner').read_text() in ('drain', 'supervised', 'unproven')
os.umask(0o077)
backend = int(sys.argv[1])
rebind = int(sys.argv[2])
assert 0 < backend <= 65535
assert 0 <= rebind <= 65535 and rebind != backend
progress = '/api/v1/media/progress'
orphan = root / 'private/orphan'
stall = orphan.exists() and orphan.read_text().startswith('stall-')
DRAIN_SECONDS = 1.0


class Front:
    def __init__(self):
        self.open = False
        self.sealed = False
        self.recovering = bool(rebind)
        self.active = 0
        self.idle = asyncio.Event()
        self.idle.set()
        self.owner_lost = asyncio.Event()
        self.peer = None
        self.requests = 0
        self.forwarded = []
        self.writes = []
        self.denied = 0
        self.failed = False
        self.pending = set()
        self.expired = False

    async def __call__(self, scope, receive, send):
        request = Request(scope, receive)
        # Decide before the first await, including before reading a POST body.
        admitted = self.open
        if admitted:
            self.active += 1
            self.idle.clear()
        try:
            assert scope['http_version'] == '1.1' and request.method in ('GET', 'POST')
            if request.headers.get('x-fixture-probe') != '1':
                self.requests += 1
                if self.peer is None:
                    self.peer = scope['client']
                assert self.peer == scope['client']
            if admitted:
                async with asyncio.timeout(None) as deadline:
                    self.pending.add(deadline)
                    try:
                        response = await self.forward(request)
                    except asyncio.CancelledError:
                        if not deadline.expired():
                            raise
                        assert stall and self.recovering and not self.open
                        self.expired = True
                        response = Response(b'outcome unknown', status_code=504,
                                            headers={'Cache-Control': 'no-store'})
                    finally:
                        self.pending.remove(deadline)
            else:
                # Consume only this bounded fixture body so h11 can reuse the connection.
                self.denied += 1
                async with asyncio.timeout(1):
                    await body(request)
                response = Response(b'draining', status_code=503, headers={'Cache-Control': 'no-store'})
            await response(scope, receive, send)
        except BaseException:
            self.failed = True
            raise
        finally:
            if admitted:
                self.active -= 1
                if not self.active:
                    self.idle.set()

    async def forward(self, request):
        path = request.url.path
        assert path in ('/api/v1/auth/token', '/Users/AuthenticateByName', '/Users/Me') or path.startswith('/api/v1/media/')
        target = httpx.URL(f'http://127.0.0.1:{backend}', path=path, query=request.scope['query_string'] or None)
        headers = {name: request.headers[name] for name in (
            'authorization', 'x-emby-token', 'content-type', 'x-ozma-legacy-credential-authorization'
        ) if name in request.headers}
        headers['connection'] = 'close'
        payload = await body(request)
        self.forwarded[-1] += 1
        if request.method == 'POST' and path == progress:
            self.writes.append(json.loads(payload)['position_ms'])
        # One fresh upstream transport per admitted request, with no retry loop.
        async with httpx.AsyncClient(transport=httpx.AsyncHTTPTransport(retries=0, trust_env=False),
                                     trust_env=False, follow_redirects=False, timeout=15) as client:
            upstream = await client.request(request.method, target, headers=headers, content=payload)
        assert len(upstream.content) <= 1024 * 1024
        headers = {k: upstream.headers[k] for k in ('content-type', 'cache-control') if k in upstream.headers}
        return Response(upstream.content, status_code=upstream.status_code, headers=headers)

    def watch_supervisor(self, pid):
        assert self.open and not self.recovering and not self.owner_lost.is_set()
        fd = os.pidfd_open(pid)
        loop = asyncio.get_running_loop()

        def lost():
            loop.remove_reader(fd)
            os.close(fd)
            self.open = False
            self.recovering = True
            if stall:
                for deadline in self.pending:
                    deadline.reschedule(loop.time() + DRAIN_SECONDS)
            self.owner_lost.set()

        loop.add_reader(fd, lost)

    def control(self, command):
        assert not self.failed
        if command.startswith('watch '):
            self.watch_supervisor(int(command.split()[1]))
            return True
        if command == 'snapshot':
            return dict(peer=self.peer, requests=self.requests, forwarded=self.forwarded,
                        writes=self.writes, denied=self.denied, active=self.active, expired=self.expired)
        if command == 'reconciled':
            assert self.expired and self.recovering and not self.active and not self.sealed
            self.expired = False
            return True
        if command == 'confirmed':
            if self.expired or self.sealed:
                return False
            assert self.recovering and not self.active and not self.open
            self.recovering = False
            return True
        if command == 'seal':
            assert not self.open and not self.active
            self.sealed = True
            return True
        if command == 'open':
            if self.recovering or self.sealed or self.open or self.active:
                return False
            self.open = True
            self.forwarded.append(0)
            return True
        if command == 'drain':
            assert self.open
            self.open = False
        assert command in ('drain', 'pending') and not self.open
        return self.active


async def body(request):
    data = bytearray()
    async for chunk in request.stream():
        assert len(data) + len(chunk) <= 8192
        data.extend(chunk)
    return bytes(data)


def reply(value):
    print(json.dumps(value), flush=True)


async def main():
    front = Front()
    config = uvicorn.Config(front, interface='asgi3', http='h11', ws='none', lifespan='off',
                            proxy_headers=False, access_log=False, log_level='warning', timeout_keep_alive=120)
    server = uvicorn.Server(config)
    reader = asyncio.StreamReader()
    await asyncio.get_running_loop().connect_read_pipe(lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer)
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(('127.0.0.1', rebind))
        listener.listen()
        task = asyncio.create_task(server.serve(sockets=[listener]))
        reply(listener.getsockname()[1])
        while line := await reader.readline():
            command = line.decode().strip()
            if command == 'stop':
                break
            if command in ('lost', 'lost-active'):
                await asyncio.wait_for(front.owner_lost.wait(), timeout=10)
                command = 'idle' if command == 'lost' else 'pending'
            if command == 'idle':
                await asyncio.wait_for(front.idle.wait(), timeout=10)
                command = 'pending'
            reply(front.control(command))
        assert not front.open and not front.active
        server.should_exit = True
        await task
        assert not front.failed
        reply(dict(peer=front.peer, requests=front.requests, forwarded=front.forwarded,
                   writes=front.writes, denied=front.denied))


asyncio.run(main())
