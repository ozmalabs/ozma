"""Synthetic XTest -> native application -> loopback controller benchmark."""
import asyncio
import ctypes as c
import json
import math
import os
from pathlib import Path
import sys
from time import perf_counter

import websockets

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from controller.appliance_publish import compile_example
from controller import display_protocol as wire


def summary(times):
    values = sorted(times)
    return {f'p{p}_ms': round(values[math.ceil(len(values)*p/100)-1], 3) for p in (50, 95, 99)}


async def main():
    if not os.environ.get('XAUTHORITY', '').startswith(('/tmp/xvfb-run.', '/tmp/opencode/xvfb-run.')):
        raise SystemExit('Run under xvfb-run only')
    x = c.CDLL('libX11.so.6')
    xt = c.CDLL('libXtst.so.6')
    x.XOpenDisplay.restype = c.c_void_p
    display = c.c_void_p(x.XOpenDisplay(None))
    assert display.value
    peer = asyncio.Future()
    example = json.loads(Path('examples/pages.json').read_text())
    definition, data = compile_example(example)

    async def server(ws):
        await ws.recv()
        await ws.send(definition)
        await ws.send(wire.encode_frame('data_update', data))
        peer.set_result(ws)
        await ws.wait_closed()

    async with websockets.serve(server, '127.0.0.1', 0) as listener:
        url = f'ws://127.0.0.1:{listener.sockets[0].getsockname()[1]}/'
        app = await asyncio.create_subprocess_exec(
            os.getenv('OZMA_BIN', 'target/release/ozma-appliance-native'), '--display', url, 'bench',
            stderr=asyncio.subprocess.PIPE, env=dict(os.environ, OZMA_UI_STATS='1'))
        frames = asyncio.Queue()

        async def read_frames():
            async for line in app.stderr:
                if line.startswith(b'ozma-frame '):
                    frames.put_nowait((perf_counter(), json.loads(line.split(b' ', 1)[1])))
                else:
                    print(line.decode().strip())

        reader = asyncio.create_task(read_frames())

        def key(sym):
            code = x.XKeysymToKeycode(display, sym)
            start = perf_counter()
            for state in (1, 0):
                assert xt.XTestFakeKeyEvent(display, code, state, c.c_ulong(0))
            x.XSync(display, False)
            return start

        async def timed(sym):
            start = key(sym)
            async with asyncio.timeout(2):
                while True:
                    at, frame = await frames.get()
                    if frame['input_us'] is not None and at >= start:
                        return 1000*(at-start)

        try:
            ws = await asyncio.wait_for(peer, 4)
            await asyncio.sleep(.15)
            pages, focus = [], []
            for _ in range(50):
                pages.append(await timed(0xff0d))
                focus.append(await timed(0xff53))
                focus.append(await timed(0xff51))
                pages.append(await timed(0xff1b))
            print('local pages', summary(pages), 'focus', summary(focus))
            await timed(0xff0d)
            receipt = []
            for n in range(40):
                start = key(0xff0d)
                frame = await asyncio.wait_for(ws.recv(), 2)
                receipt.append(1000*(perf_counter()-start))
                action = wire.decode_frame(frame)[1].action
                assert action.action_id == 7
                if n == 0:
                    # Press must paint before the controller responds. A stale
                    # receipt must not clear it, even after the minimum flash.
                    while True:
                        at, f = await asyncio.wait_for(frames.get(), 1)
                        if at >= start and f['input_us'] is not None:
                            break
                    async def acknowledge(k):
                        await ws.send(json.dumps({'type':'receipt','result':'received','key':str(k)}))
                    await acknowledge(action.idempotency_key ^ 1)
                    await asyncio.sleep(.18)
                    assert frames.empty()
                    await acknowledge(action.idempotency_key)
                    _, f = await asyncio.wait_for(frames.get(), .4)
                    assert f['input_us'] is None
                    print('Pressed before reply; stale receipt ignored; matching receipt released')
                await asyncio.sleep(.005)
            print('action receipt', summary(receipt))
            await asyncio.sleep(.2)
            await timed(0xff1b)
            for rate in (30, 60):
                start = perf_counter()
                for i in range(rate):
                    await asyncio.sleep(max(0, start+i/rate-perf_counter()))
                    example['values']['source'] = f'Input {i}'
                    _, update = compile_example(example)
                    data.sequence += 1
                    update.sequence = data.sequence
                    await ws.send(wire.encode_frame('data_update', update))
                await asyncio.sleep(.1)
                count = 0
                while not frames.empty():
                    at, f = frames.get_nowait()
                    count += int(at >= start and f['updates'] > 0)
                print(f'{rate} Hz: {count}/{rate} updates presented')
                assert count > 0
            key(0xff1b)
            assert await asyncio.wait_for(app.wait(), 3) == 0
        finally:
            if app.returncode is None:
                app.terminate()
                await app.wait()
            await reader


if __name__ == '__main__':
    asyncio.run(main())
