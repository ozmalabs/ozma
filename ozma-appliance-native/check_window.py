"""Exercise one native window against the real Ozma screen server under Xvfb."""
import asyncio
import ctypes as c
import json
import os
from pathlib import Path
import subprocess
import sys

import websockets

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'controller'))
from screen_manager import ScreenManager
from screen_server import ScreenWebSocketServer


async def main():
    if not os.environ.get('XAUTHORITY', '').startswith(('/tmp/xvfb-run.', '/tmp/opencode/xvfb-run.')):
        raise SystemExit('Use xvfb-run -a -s "-screen 0 1280x720x24" python3 check_window.py')
    x = c.CDLL('libX11.so.6')
    test = c.CDLL('libXtst.so.6')
    x.XOpenDisplay.restype = c.c_void_p
    display = c.c_void_p(x.XOpenDisplay(None))
    assert display.value
    for name in ('OZMA_SCREEN_TOKEN', 'OZMA_SCREEN_TOKEN_FILE'):
        os.environ.pop(name, None)
    manager = ScreenManager()
    received = asyncio.Queue()
    server = ScreenWebSocketServer(manager, interaction_handler=lambda device, msg: received.put_nowait((device, msg)))

    async def key(keysym):
        code = x.XKeysymToKeycode(display, keysym)
        for state in (1, 0):
            assert test.XTestFakeKeyEvent(display, code, state, c.c_ulong(0))
            x.XSync(display, False)
            await asyncio.sleep(.12)

    async def check(*labels):
        await asyncio.sleep(.4)
        image = subprocess.check_output(['import', '-window', 'root', 'png:-'])
        text = subprocess.check_output(['tesseract', 'stdin', 'stdout', '--psm', '6'], input=image).decode()
        assert all(label in text for label in labels), text
        print(*labels)
        return text

    async with websockets.serve(server._handle_client, '127.0.0.1', 0) as listener:
        url = f'ws://127.0.0.1:{listener.sockets[0].getsockname()[1]}/'
        app = await asyncio.create_subprocess_exec('target/debug/ozma-appliance-native', '--display', url, 'fixture-screen')
        try:
            async with asyncio.timeout(5):
                while 'fixture-screen' not in server._clients:
                    await asyncio.sleep(.02)
            driver = server._clients['fixture-screen'][1].driver
            await driver.push_data({'node_name': 'Studio', 'scenario_name': 'Recording', '@active.cpu_usage': 39})
            await check('System Status Panel', 'Studio')
            await driver.push_data({'node_name': 'Kitchen'})
            await check('Kitchen', 'Recording')
            await driver.push_layout({'type': 'column', 'name': 'Library', 'fields': {'title': 'string'},
                'children': [{'type': 'text', 'metric': 'title'}, {'type': 'row', 'children': [
                    {'type': 'text', 'text': 'Details', 'action': 'inspect'},
                    {'type': 'text', 'text': 'Next', 'action': 'next', 'params': {'item': '{title}'}}]}]})
            await driver.push_data({'title': 'Atlas'})
            text = await check('Library', 'Atlas', 'Details', 'Next')
            assert 'Kitchen' not in text
            await key(0xff53)
            await key(0xff0d)
            device, msg = await asyncio.wait_for(received.get(), 3)
            assert device == msg.target_id == 'fixture-screen'
            assert msg.action.action_id == next(a.id for a in driver.definition.actions if a.key == 'next')
            assert json.loads(msg.action.params_json) == {'item': 'Atlas'}
            await key(0xff1b)
            assert await asyncio.wait_for(app.wait(), 3) == 0
            assert received.empty()
            print('One interaction received; clean exit')
        finally:
            if app.returncode is None:
                app.terminate()
                await app.wait()


if __name__ == '__main__':
    asyncio.run(main())
