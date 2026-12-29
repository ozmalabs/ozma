"""Installed WASM vs native SHA-256 on full 1080p images; synthetic loopback only."""
import asyncio
import json
import os
import secrets
import subprocess
import sys
import tempfile
from pathlib import Path

from aiohttp import web
from playwright.async_api import async_playwright
from importlib import import_module


async def main(binary, dest):
    here = Path(__file__).resolve().parent
    archive, = (here / 'dist').glob('*.tgz')
    folder = Path(dest)
    folder.mkdir()
    records = folder / 'tiles.bin'
    with records.open('xb') as stream:
        result = subprocess.run([binary], stdout=stream, stderr=subprocess.PIPE, check=True)
    manifests = [json.loads(line) for line in result.stderr.splitlines()]
    if os.getenv('OV_TILE_REPAIR') is not None:
        manifests[0]['repair']=True
    assert len(manifests) == int(os.getenv('OV_TILE_FRAMES','24')) and sum(f['bytes'] for f in manifests) == records.stat().st_size
    (folder / 'frames.json').write_text(json.dumps(manifests, indent=2)+'\n')
    sys.path.insert(0, str(here.parent/'interop'))
    verify = import_module('archive.verify').verify
    replay = folder / 'reopened.bin'
    with records.open('rb') as source, replay.open('xb') as output:
        count = verify(source, export=output, max_bytes=256 << 20)
        if count != sum(m['count'] for m in manifests):
            raise AssertionError('archive count')

    async def home(_):
        return web.Response(text='<!doctype html><title>Tiles</title>', content_type='text/html')

    keys = {role:secrets.token_urlsafe(24) for role in ('origin','relay','viewer')}
    workers = {}

    async def transform(request):
        role = request.match_info['role']
        if role not in keys or request.query.get('key') != keys[role] or role in workers:
            raise web.HTTPForbidden()
        ws = web.WebSocketResponse(max_msg_size=131072)
        await ws.prepare(request)
        workers[role] = ws
        try:
            async for msg in ws:
                if msg.type != web.WSMsgType.BINARY or len(msg.data)<2:
                    break
                if role == 'viewer':
                    target = {1:'origin',2:'relay'}.get(msg.data[0])
                    if not target:
                        break
                    await workers[target].send_bytes(msg.data[1:])
                else:
                    await workers['viewer'].send_bytes(msg.data)
        finally:
            workers.pop(role,None)
        return ws

    async def stream_frames(request):
        ws = web.WebSocketResponse(max_msg_size=16)
        await ws.prepare(request)
        with replay.open('rb') as stream:
            for frame in manifests:
                if await ws.receive_str(timeout=15) != 'next':
                    raise ValueError('unexpected client request')
                await ws.send_bytes(stream.read(frame['bytes']))
        await ws.close()
        return ws

    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(['npm','install','--offline','--ignore-scripts','--no-audit','--no-fund',str(archive)],
                       cwd=tmp, check=True)
        app = web.Application()
        app.router.add_get('/', home)
        app.router.add_get('/stream', stream_frames)
        app.router.add_get('/transform/{role}', transform)
        app.router.add_static('/pkg', Path(tmp)/'node_modules/@ozmalabs/ozmavideo')
        runner = web.AppRunner(app)
        await runner.setup()
        try:
            site = web.TCPSite(runner,'127.0.0.1',0)
            await site.start()
            async with async_playwright() as pw:
                browser = await pw.firefox.launch()
                peers = [browser,await pw.firefox.launch(),await pw.firefox.launch()]
                pages = [await peer.new_page() for peer in peers]
                for page, role in zip(pages,keys):
                    await page.goto(f'http://127.0.0.1:{runner.addresses[0][1]}/')
                    await page.evaluate((here/'tile_worker.js').read_text(),[role,keys[role]])
                page = pages[-1]
                stats = await asyncio.wait_for(page.evaluate((here/'tile_check.js').read_text(), manifests),60)
                await asyncio.gather(*(peer.close() for peer in peers))
                stats.update(replayed_records=count,wire_bytes=records.stat().st_size, raw_bytes=len(manifests)*1920*1080*4,
                             encode_us=[m['encode_us'] for m in manifests],
                             kinds=[sum(m['kinds'][i] for m in manifests) for i in range(len(manifests[0]['kinds']))])
                print(json.dumps(stats))
                (folder/'result.json').write_text(json.dumps(stats,indent=2)+'\n')
        finally:
            await runner.cleanup()


if __name__ == '__main__':
    asyncio.run(main(*sys.argv[1:]))
