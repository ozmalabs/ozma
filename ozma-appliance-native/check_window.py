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
from screen_server import ScreenWebSocketServer, SCENE_TYPE
from display_protocol import scene_pb2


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
            assert server._clients['fixture-screen'][1].display_method == 'native-widgets'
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

    # Feed the operator CLI's exact wire output through the actual Rust decoder.
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    from controller.appliance_publish import compile_example, native_offer
    from controller import display_protocol as wire
    async def publish(ws):
        assert native_offer(json.loads(await ws.recv()))
        frame, update = compile_example(json.loads(Path('examples/rich.json').read_text()))
        await ws.send(frame)
        await ws.send(wire.encode_frame('data_update', update))
        await ws.wait_closed()

    async with websockets.serve(publish, '127.0.0.1', 0) as listener:
        url = f'ws://127.0.0.1:{listener.sockets[0].getsockname()[1]}/'
        app = await asyncio.create_subprocess_exec('target/debug/ozma-appliance-native', '--display', url, 'fixture-screen',
                                                   env=dict(os.environ, OZMA_WIDGET_ASSET_DIR='examples'))
        try:
            await check('Mix room', 'Listen here')
        finally:
            app.terminate()
            await app.wait()

    server = ScreenWebSocketServer(manager, display_requirement={'content_type': SCENE_TYPE})
    async with websockets.serve(server._handle_client, '127.0.0.1', 0) as listener:
        url = f'ws://127.0.0.1:{listener.sockets[0].getsockname()[1]}/'
        app = await asyncio.create_subprocess_exec('target/debug/ozma-appliance-native', '--display', url, 'scene-panel')
        try:
            async with asyncio.timeout(5):
                while 'scene-panel' not in server._clients:
                    await asyncio.sleep(.02)
            assert server._clients['scene-panel'][1].display_method == 'native-scene'
            graph = scene_pb2.SceneSnapshot(revision=1, roots=[0])
            graph.nodes.add(id=0).video.CopyFrom(scene_pb2.VideoSurface(id=1, channel=2))
            image = graph.nodes.add(id=1, parent=0)
            image.image.id = 42
            image.transform.width, image.transform.height = 320, 160
            png = subprocess.check_output(['convert','-size','1x1','xc:red','PNG32:-'])
            await server.push_scene('scene-panel', graph)
            await server.push_scene_png('scene-panel', 42, png)

            async def pixel():
                await asyncio.sleep(.45)
                return subprocess.check_output(['import','-window','root','-crop','1x1+80+80','-depth','8','rgb:-'])

            assert await pixel() == bytes([255,0,0])
            commit = scene_pb2.SceneCommit(revision=2, base_revision=1)
            commit.operations.add(node_id=1, remove=True)
            await server.push_scene('scene-panel', commit)
            assert await pixel() == bytes(3)
            await key(0xff1b)
            assert await asyncio.wait_for(app.wait(), 3) == 0
            print('Scene snapshot, delayed PNG, removal and pixel readback passed')
        finally:
            if app.returncode is None:
                app.terminate()
                await app.wait()


if __name__ == '__main__':
    asyncio.run(main())
