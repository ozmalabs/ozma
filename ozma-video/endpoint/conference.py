"""Loopback selective forwarding between three independent Firefox processes."""
import asyncio
import json
import os
import secrets
from collections import Counter
from pathlib import Path

from aiohttp import web, WSMsgType


class Conference:
    def __init__(self):
        self.links = {}
        self.counts = Counter()
        self.subscriptions = {'red': {'gallery'}, 'blue': {'gallery', 'red'}}
        self.workers = {}
        self.credentials = {role: secrets.token_urlsafe(32) for role in ('gallery','red','blue')}

    async def operations(self, request):
        role = request.match_info['role']
        if role not in self.credentials or role in self.workers or not secrets.compare_digest(
                request.query.get('key', '').encode(), self.credentials[role].encode()):
            raise web.HTTPForbidden()
        ws = web.WebSocketResponse(max_msg_size=4096)
        await ws.prepare(request)
        self.workers[role] = ws
        try:
            async for msg in ws:
                if msg.type != WSMsgType.BINARY or not msg.data:
                    break
                if role == 'gallery':
                    target = {1:'blue',2:'red'}.get(msg.data[0])
                    if target is None:
                        break
                    await self.workers[target].send_bytes(msg.data[1:])
                else:
                    await self.workers['gallery'].send_bytes(msg.data)
        finally:
            self.workers.pop(role, None)
        return ws

    async def socket(self, request):
        who, source = request.match_info['who'], request.match_info['source']
        if source not in self.subscriptions or (who != source and who not in self.subscriptions[source]):
            raise web.HTTPForbidden()
        ws = web.WebSocketResponse(max_msg_size=1115)
        await ws.prepare(request)
        self.links[who, source] = ws
        try:
            async for msg in ws:
                if who != source or msg.type != WSMsgType.BINARY:
                    break
                self.counts[source] += 1
                for viewer in sorted(self.subscriptions[source]):
                    if viewer not in self.subscriptions[source]:
                        continue
                    await self.links[viewer, source].send_bytes(msg.data)
                    self.counts[f'{source}->{viewer}'] += 1
        finally:
            self.links.pop((who, source), None)
        return ws

    async def run(self, playwright, first, url):
        others = []
        server = None
        binary = os.getenv('OV_SFU')
        batch = int(os.getenv('OV_BATCH','12'))
        if not 12 <= batch <= 600:
            raise ValueError('OV_BATCH must be 12..600')
        try:
            config = {}
            if binary:
                server = await asyncio.create_subprocess_exec(binary,stdin=asyncio.subprocess.PIPE,
                                                               stdout=asyncio.subprocess.PIPE)
                config = json.loads(await asyncio.wait_for(server.stdout.readline(), 5))
            for _ in range(2):
                others.append(await playwright.firefox.launch())
            pages = [first] + [await browser.new_page() for browser in others]
            script = Path(__file__).with_name('conference.js').read_text()
            await asyncio.gather(*(p.goto(url) for p in pages))
            await asyncio.gather(*(p.evaluate(script, [name, batch, config.get('port'),
                                                        config.get('tokens',{}).get(name),self.credentials[name],
                                                        os.getenv('OV_IMPAIR')=='1']) for p, name in
                                   zip(pages, ('red', 'blue', 'gallery'))))
            red, blue, gallery = pages
            workers = [gallery, blue, red]
            observations = await asyncio.gather(*(p.evaluate('benchmark()') for p in workers))
            by_site = dict(zip(('browser','relay','origin'), workers))
            await gallery.evaluate('reports=>plan(reports)', observations)
            sites = []
            for i, site in enumerate(by_site):
                result = await gallery.evaluate('i=>step(i)', i)
                if result != {'id': site, 'pixels': [10+i,8,7,6,1,0,11,255]}:
                    raise AssertionError(site)
                sites.append(site)
            if await gallery.evaluate('step(3)') is not None:
                raise AssertionError('expired route')
            for start in (0, batch):
                await asyncio.gather(*(p.evaluate('n=>publishBatch(n)', start) for p in (red, blue)))
                await asyncio.gather(red.evaluate('n=>verify(n)', start+batch),
                                     gallery.evaluate('n=>verify(n)', start+batch))
                if not start:
                    if server:
                        server.stdin.write(b'revoke\n')
                        if await asyncio.wait_for(server.stdout.readline(),5) != b'revoked\n':
                            raise AssertionError('native withdrawal failed')
                    self.subscriptions['blue'].remove('gallery')
                    before = self.counts['blue->gallery']
                    await gallery.evaluate('withdraw()')
            if not server and (self.counts['blue->gallery'] != before or not before
                    or self.counts['blue->red'] != self.counts['blue']
                    or self.counts['red->gallery'] != self.counts['red']):
                raise AssertionError(self.counts)
            reports = await asyncio.gather(*(p.evaluate('finish()') for p in pages))
            if server:
                server.stdin.write(b'done\n')
                if await asyncio.wait_for(server.wait(),5):
                    raise AssertionError('native SFU shutdown')
            print(json.dumps({'relay':'native' if server else 'python','fragments':self.counts,
                              'peers': reports, 'placement': sites}))
        finally:
            if server and server.returncode is None:
                server.kill()
                await server.wait()
            await asyncio.gather(*(b.close() for b in others))
