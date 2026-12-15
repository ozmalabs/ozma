#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Controlled Desks for the P1 gate: answer the grid health check.

Inside the gate's network namespace the Desk addresses of the fixtures
(192.0.2.10 and 192.0.2.11, port 7380) and a third Desk outside the egress
profile (192.0.2.12) are local addresses; nftables redirects their port 7380
to the ports below, so nothing binds 7380.

    desk_stub.py LISTEN... --control 127.0.0.1:18399

LISTEN is ``ip:port``. ``GET /api/v1/status`` answers 200 while the Desk is
up and 503 while it is down. Control: ``GET /hits`` (per Desk address),
``POST /set?ip=A&up=0|1``, ``POST /reset`` (all up, hits cleared).
"""
import asyncio
import json
import sys
from urllib.parse import parse_qs, urlsplit

UP = {}
HITS = {}


async def read_request(reader):
    head = await reader.readuntil(b'\r\n\r\n')
    line = head.split(b'\r\n', 1)[0].decode('latin-1')
    method, target, _ = line.split(' ', 2)
    return method, target


def respond(writer, status, body):
    data = json.dumps(body).encode()
    writer.write(f'HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {len(data)}\r\n'
                 f'connection: close\r\n\r\n'.encode() + data)


def desk(ip):
    async def handle(reader, writer):
        try:
            _, target = await read_request(reader)
            HITS[ip] = HITS.get(ip, 0) + 1
            if urlsplit(target).path == '/api/v1/status' and UP.get(ip, True):
                respond(writer, 200, {'status': 'ok', 'desk': ip})
            else:
                respond(writer, 503, {'status': 'down'})
            await writer.drain()
        except (asyncio.IncompleteReadError, ConnectionError, ValueError):
            pass
        finally:
            writer.close()
    return handle


async def control(reader, writer):
    try:
        method, target = await read_request(reader)
        url = urlsplit(target)
        q = {k: v[-1] for k, v in parse_qs(url.query).items()}
        if url.path == '/hits':
            respond(writer, 200, {'hits': HITS, 'up': UP})
        elif method == 'POST' and url.path == '/set':
            UP[q['ip']] = q.get('up') == '1'
            respond(writer, 200, {'up': UP})
        elif method == 'POST' and url.path == '/reset':
            UP.clear()
            HITS.clear()
            respond(writer, 200, {'reset': True})
        else:
            respond(writer, 404, {})
        await writer.drain()
    finally:
        writer.close()


async def main(argv):
    servers = []
    listen = [a for a in argv if not a.startswith('--')]
    ctl = argv[argv.index('--control') + 1]
    listen.remove(ctl)
    for spec in listen:
        ip, port = spec.rsplit(':', 1)
        servers.append(await asyncio.start_server(desk(ip), ip, int(port)))
    host, port = ctl.rsplit(':', 1)
    servers.append(await asyncio.start_server(control, host, int(port)))
    print('desk stubs ready', flush=True)
    await asyncio.gather(*(s.serve_forever() for s in servers))


if __name__ == '__main__':
    asyncio.run(main(sys.argv[1:]))
