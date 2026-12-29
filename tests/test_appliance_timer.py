# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import json
import socket
import ssl
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from aiohttp import ClientSession, CookieJar, WSMsgType, WSServerHandshakeError, web

from controller.appliance_timer import TimerOwner, create_app, display
from controller.appliance_timer_access import COOKIE, TimerAccess


class Clock:
    now = 1000

    def __call__(self):
        return self.now


class OwnerTest(unittest.TestCase):
    def test_partial_lan_configuration_never_starts(self):
        result = subprocess.run(
            [
                sys.executable,
                "-m",
                "controller.appliance_timer",
                "--db",
                ":memory:",
                "--lan-bind",
                "127.0.0.1",
                "--port",
                "0",
            ],
            check=False,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--grants together", result.stderr)

    def test_replay(self):
        clock = Clock()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "timer.db"
            owner = TimerOwner(path, clock)
            self.assertEqual(owner.apply("touch", 1, "start", 1, 0), "applied")
            self.assertEqual(owner.apply("touch", 2, "extend", 0, 1), "invalid")
            self.assertEqual(owner.apply("touch", 2, "extend", 1, 1), "applied")
            owner.db.close()
            owner = TimerOwner(path, clock)
            self.assertEqual(owner.apply("touch", 2, "extend", 1, 1), "duplicate")
            self.assertEqual(owner.apply("touch", 2, "cancel", 1, 2), "conflict")
            self.assertEqual(owner.state(), (2, "Running", 1120))
            self.assertEqual(owner.apply("touch", 3, "cancel", 1, 2), "applied")
            clock.now += 130
            self.assertEqual(owner.state(), (3, "Cancelled", 0))
            self.assertEqual(owner.apply("touch", 4, "start", 1, 3), "applied")
            self.assertEqual(owner.apply("touch", 5, "extend", 1, 2), "stale")
            clock.now += 60
            self.assertEqual(owner.apply("touch", 6, "extend", 1, 4), "stale")
            owner.db.close()
            owner = TimerOwner(path, clock)
            self.assertEqual(owner.state(), (5, "Expired", 0))
            owner.db.close()

    def test_input_policy(self):
        owner = TimerOwner(":memory:")
        self.addCleanup(owner.db.close)
        invoke = display.action_pb2.ActionInvoke(
            action_id=1, idempotency_key=12, params=b'{"version":1,"revision":0}'
        )
        frame = display.encode_frame("action_invoke", invoke)
        self.assertEqual(owner.invoke("display", frame, True), "denied")
        self.assertEqual(owner.invoke("touch", frame, False), "denied")
        self.assertEqual(owner.invoke("remote", frame, True), "invalid")
        self.assertEqual(owner.state(), (0, "Ready", 0))


class SecureTimerTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        cert, key = root / "cert.pem", root / "key.pem"
        subprocess.run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-keyout",
                key,
                "-out",
                cert,
            ],
            check=True,
            capture_output=True,
        )
        self.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.context.load_cert_chain(cert, key)
        self.trust = ssl.create_default_context(cafile=cert)
        self.path = root / "access.db"

    async def asyncSetUp(self):
        sock = socket.socket()
        self.addCleanup(sock.close)
        sock.bind(("127.0.0.1", 0))
        self.origin = f"https://127.0.0.1:{sock.getsockname()[1]}"
        self.clock = Clock()
        self.owner = TimerOwner(":memory:", self.clock)
        self.operator = TimerAccess(self.path, self.clock)
        self.bindings = {}
        from controller.media_publication import MediaRegistrations
        self.controls = MediaRegistrations()
        self.addCleanup(self.operator.db.close)
        runner = web.AppRunner(
            create_app(
                self.owner,
                origin=self.origin,
                access=TimerAccess(self.path, self.clock),
                preview_for=lambda *key: self.bindings.get(key),
                intent_for=self.controls,
            )
        )
        await runner.setup()
        self.addAsyncCleanup(runner.cleanup)
        await web.SockSite(runner, sock, ssl_context=self.context).start()

    def client(self):
        client = ClientSession(base_url=self.origin, cookie_jar=CookieJar(unsafe=True))
        self.addAsyncCleanup(client.close)
        return client

    async def pair(self, client):
        async with client.post(
            "/pair", headers={"Origin": self.origin}, ssl=self.trust
        ) as response:
            self.assertEqual(response.status, 200)
            cookie = response.cookies[COOKIE]
            self.assertTrue(cookie["httponly"] and cookie["secure"])
            self.assertEqual(cookie["samesite"], "Strict")
            return (await response.json())["code"]

    async def register(self, client, role, **options):
        ws = await client.ws_connect("/ws", origin=self.origin, ssl=self.trust)
        self.addAsyncCleanup(ws.close)
        await ws.send_json(
            {
                "type": "register",
                "device_id": role,
                "protocol": "protobuf",
                "method": "browser-definition",
                **options,
            }
        )
        return ws

    async def test_admission(self):
        client = self.client()
        for path, status in [("/role", 401), ("/timer.js", 401), ("/?mode=touch", 403)]:
            async with client.get(path, ssl=self.trust) as response:
                self.assertEqual(response.status, status)
        for headers in [
            {},
            {"Origin": "https://other.invalid"},
            {"Origin": "https://other.invalid", "Host": "other.invalid"},
        ]:
            async with client.post(
                "/pair", headers=headers, ssl=self.trust
            ) as response:
                self.assertEqual(response.status, 403)
        with self.assertRaises(WSServerHandshakeError) as denied:
            await self.register(client, "touch")
        self.assertEqual(denied.exception.status, 401)
        code = await self.pair(client)
        self.clock.now += 120
        with self.assertRaises(ValueError):
            self.operator.grant(code, "touch", 60)
        code = await self.pair(client)
        self.operator.grant(code, "display", 60)
        with self.assertRaises(ValueError):
            self.operator.grant(code, "touch", 60)
        other = await self.pair(self.client())
        with self.assertRaises(ValueError):
            self.operator.grant(other, "display", 60)
        for origin in [None, "https://other.invalid"]:
            with self.assertRaises(WSServerHandshakeError) as denied:
                await client.ws_connect("/ws", origin=origin, ssl=self.trust)
            self.assertEqual(denied.exception.status, 403)
        wrong = await self.register(client, "touch")
        self.assertEqual((await wrong.receive(timeout=2)).data, 1008)
        ws = await self.register(client, "display")
        self.assertEqual((await ws.receive_json())["type"], "registered")
        await ws.receive_bytes()
        await ws.receive_bytes()
        await ws.send_str("renew")
        await ws.receive_bytes()
        await ws.send_bytes(
            display.encode_frame(
                "action_invoke",
                display.action_pb2.ActionInvoke(
                    action_id=1, idempotency_key=1, params=b'{"version":1,"revision":0}'
                ),
            )
        )
        self.assertEqual((await ws.receive_json())["result"], "denied")
        self.clock.now += 60
        while (message := await ws.receive(timeout=2)).type == WSMsgType.BINARY:
            pass
        self.assertEqual(message.data, 1008)
        self.assertEqual(self.owner.state()[0], 0)
        with self.assertRaises(WSServerHandshakeError):
            await self.register(client, "display")

    async def test_motion_asset(self):
        client = self.client()
        self.operator.grant(await self.pair(client), 'display', 60)
        async with client.get('/interaction-motion.js', ssl=self.trust) as response:
            self.assertEqual(response.status, 200)
            self.assertIn('export function createDisplayMotion', await response.text())
        async with client.get('/interaction-appearance.js', ssl=self.trust) as response:
            self.assertEqual(response.status, 200)
            self.assertIn('appearanceFromVibe', await response.text())
        async with client.get('/interaction-composition.js', ssl=self.trust) as response:
            self.assertEqual(response.status, 200)
        async with client.get('/activity-art.js', ssl=self.trust) as response:
            self.assertEqual(response.status, 200)

    async def test_diagnostics_access(self):
        client = self.client()

        async def check(status):
            for path in ("/diagnostics", "/diagnostics.js"):
                async with client.get(path, ssl=self.trust) as response:
                    self.assertEqual(response.status, status)
                    self.assertEqual(response.headers["Cache-Control"], "no-store")

        await check(401)
        code = await self.pair(client)
        await check(401)
        self.operator.grant(code, "display", 60)
        await check(200)
        self.operator.revoke("display")
        await check(401)
        self.operator.grant(await self.pair(client), "remote", 60)
        self.clock.now += 60
        await check(401)

    async def test_browser_diagnostics(self):
        from playwright.async_api import async_playwright, expect

        pw = await async_playwright().start()
        self.addAsyncCleanup(pw.stop)
        browser = await pw.firefox.launch()
        self.addAsyncCleanup(browser.close)
        page = await browser.new_page(ignore_https_errors=True)
        errors = []
        page.on("pageerror", lambda error: errors.append(error))
        await page.goto(self.origin)
        await page.get_by_role("button", name="Request pairing").click()
        await expect(page.locator("output")).not_to_be_empty()
        self.operator.grant(await page.locator("output").inner_text(), "remote", 60)
        await expect(page.get_by_role("button", name="Start 1 minute")).to_be_focused()
        await page.keyboard.press("ArrowDown")
        await expect(page.get_by_role("link", name="Browser diagnostics")).to_be_focused()
        requests = []
        page.on("request", lambda req: requests.append((req.method, req.url)))
        page.on("websocket", lambda ws: requests.append(("WS", ws.url)))
        await page.keyboard.press("Enter")
        await expect(page.locator("#progress")).to_have_text("Checks complete.")
        await expect(page.locator("#display")).to_contain_text("CSS pixels")
        await expect(page.locator("#display")).to_contain_text("WebSocket API present")
        await expect(page.locator("#codecs")).to_contain_text("Dolby Vision Profile 5")
        await expect(page.locator("main")).to_contain_text("HDR output: unverified")
        self.assertNotIn(await page.evaluate("navigator.userAgent"), await page.inner_text("body"))
        self.assertEqual(requests, [("GET", self.origin + path) for path in ("/diagnostics", "/diagnostics.js")])
        await expect(page.locator("#back")).to_be_focused()
        await page.keyboard.press("Enter")
        await expect(page.locator("#screen")).to_contain_text("Ready")

        await page.add_init_script("""if (location.pathname === '/diagnostics') {
          window.WebSocket = window.matchMedia = HTMLMediaElement.prototype.canPlayType = undefined;
          Object.defineProperty(navigator, 'mediaCapabilities', {value: undefined, configurable: true});
        }""")
        await page.get_by_role("link", name="Browser diagnostics").click()
        await expect(page.locator("#progress")).to_have_text("Checks complete.")
        await expect(page.locator("#codecs dd").first).to_have_text(
            "canPlayType: unavailable · MediaCapabilities: unavailable"
        )
        await expect(page.locator("#display dt", has_text="WSS").locator("+ dd")).to_have_text("unavailable")
        await page.evaluate("""() => {
          let count = 0;
          Object.defineProperty(navigator, 'mediaCapabilities', {value: {decodingInfo() {
            if (++count === 1) return new Promise(() => {});
            if (count === 2) return Promise.reject(new Error('private detail'));
            if (count === 3) throw new Error('private detail');
            return Promise.resolve({supported: false});
          }}});
          const script = document.createElement('script');
          script.src = '/diagnostics.js';
          document.body.appendChild(script);
        }""")
        await expect(page.locator("#codecs")).to_contain_text("timed out")
        for result in ("query rejected", "error", "unsupported"):
            await expect(page.locator("#codecs")).to_contain_text("MediaCapabilities: " + result)
        self.assertNotIn("private detail", await page.inner_text("body"))
        self.assertFalse(errors)
        self.assertEqual(self.owner.state()[0], 0)

    async def test_paired_owner_adjustment(self):
        from controller.appliance_publish import MIME, Publications
        from controller.media_publication import AdjustmentPublication
        from controller.tests.test_mesh_manipulation import AdjustmentFixture

        fixture = AdjustmentFixture()
        fixture.setup_adjustments()
        client = self.client()
        self.operator.grant(await self.pair(client), 'remote', 60)
        digest, = self.operator.db.execute("SELECT digest FROM timer_access WHERE role='remote'").fetchone()
        publications = Publications(self.operator)
        async def read_owner():
            fixture.mesh.observe('room','lights',2,level=72)
        binding = AdjustmentPublication(fixture.link,modality='touch',read_owner=read_owner)
        snapshot = binding.snapshot()
        publications.change('publish',snapshot)
        generation,_,_ = publications.current(digest)
        self.controls.register(digest,generation,binding)
        offer = {'methods':[dict(id='native-widgets', location='device', accepts=[MIME],
                                interactions=['buttons','focus'])]}
        ws = await self.register(client,'remote',display=offer,media_receipts=True)
        self.assertEqual((await ws.receive_json())['type'],'registered')
        _, original = display.decode_frame(await ws.receive_bytes(timeout=3))
        await ws.receive_bytes(timeout=3)
        event = display.action_pb2.InteractionEvent(node_id=41,target_id=original.id,
            action=display.action_pb2.ActionInvoke(action_id=41,idempotency_key=55,
                params_json=b'{"brightness":72}'))
        await ws.send_bytes(display.encode_frame('interaction_event',event))
        msg = await ws.receive(timeout=3)
        while msg.type == WSMsgType.BINARY:
            msg = await ws.receive(timeout=3)
        self.assertEqual(json.loads(msg.data),dict(type='receipt',key='55',result='confirmed'))
        _, fresh = display.decode_frame(await ws.receive_bytes(timeout=3))
        _, update = display.decode_frame(await ws.receive_bytes(timeout=3))
        composition = json.loads(fresh.definition_json)['meta']['ozma_ir']['composition']
        self.assertEqual(composition['observed_after'],original.id)
        self.assertEqual(composition['intent_action'],41)
        field = next(f.id for f in fresh.fields if f.key=='lights.level')
        self.assertEqual(next(v.unsigned for v in update.values if v.field_id==field),72)
        self.assertEqual(fixture.calls,[('one',72)])
        self.assertEqual(self.owner.state()[0],0)

    async def test_paired_media_dispatch(self):
        from controller.appliance_publish import MIME, Publications
        from controller.media_publication import MediaPublication
        from controller.media_execution import SEEK, TRACKS
        from controller.tests.test_media_execution import ExecutionFixture

        fixture = ExecutionFixture()
        fixture.addCleanup = self.addCleanup
        fixture.setup_execution()
        client = self.client()
        self.operator.grant(await self.pair(client), 'remote', 60)
        digest, = self.operator.db.execute("SELECT digest FROM timer_access WHERE role='remote'").fetchone()
        publications = Publications(self.operator)
        offer = {'methods':[dict(id='native-widgets', location='device', accepts=[MIME],
                                interactions=['buttons','focus'])]}

        def make_binding(op, displayed, project_next=None):
            def build(payload):
                params = dict(position_seconds=payload['seek']) if op == SEEK else dict(payload=payload)
                return fixture.bind(op, displayed=displayed, **params)
            comp = dict(mode='grid', anchor='none')
            if op == SEEK:
                comp['adjustments'] = {'1':dict(param='seek',field='position',min=0,max=120,step=1,unit='s')}
            else:
                comp['choices'] = {'1':dict(editions=fixture.editions)}
            doc = dict(version=1, actions=[fixture.bind(op).definition()],
                       fields=[dict(id=1,key='position',type='uint')],
                       layout=dict(type='row',children=[dict(label='Player',action='playback')]),
                       meta=dict(ozma_ir=dict(composition=comp)))
            return MediaPublication(dict(definition=doc,values=dict(position=displayed.position)),
                                    1,op,seat='desk',build=build,project_next=project_next)

        def publish(op, project_next=None):
            binding = make_binding(op,fixture.router.state,project_next)
            snapshot = binding.snapshot()
            publications.change('publish',snapshot)
            generation,_,_ = publications.current(digest)
            self.controls.register(digest,generation,binding)
            return snapshot['definition']['id'], binding

        async def connect(**options):
            ws = await self.register(client,'remote',**options)
            self.assertEqual((await ws.receive_json())['type'],'registered')
            await ws.receive_bytes(timeout=3)
            await ws.receive_bytes(timeout=3)
            return ws

        async def send(ws,target,payload,key=11, *, correlated=False):
            event = display.action_pb2.InteractionEvent(node_id=1,target_id=target,
                action=display.action_pb2.ActionInvoke(action_id=1,idempotency_key=key,
                    params_json=json.dumps(payload).encode()))
            await ws.send_bytes(display.encode_frame('interaction_event',event))
            while True:
                response = await ws.receive(timeout=5)
                if response.type == WSMsgType.TEXT:
                    result = json.loads(response.data)
                    if correlated:
                        self.assertEqual(result.pop('key'),str(key))
                    self.assertEqual(set(result),{'type','result'})
                    return result['result']
                self.assertEqual(response.type,WSMsgType.BINARY)

        target, binding = publish(TRACKS)
        request = fixture.payload(0)
        browser = await connect(paired_previews=True)
        self.assertEqual(await send(browser,target,request),'denied')
        ws = await connect(display=offer)
        self.assertEqual(await send(ws,target,request,0),'denied')
        self.assertEqual(await send(ws,target,request | dict(audio_id='f'*64)),'denied')
        self.assertFalse(fixture.router.effects)
        import asyncio
        other = await connect(display=offer)
        results = await asyncio.gather(send(ws,target,request),send(other,target,request,12))
        self.assertCountEqual(results,['confirmed','denied'])
        self.assertEqual(binding.readback,fixture.router.state)
        self.assertEqual(len(fixture.router.effects),2)
        await ws.close()
        ws = await connect(display=offer)
        self.assertEqual(await send(ws,target,request,12),'denied')
        self.assertEqual(len(fixture.router.effects),2)
        new_target, binding = publish(SEEK)
        ws = await connect(display=offer)
        self.assertEqual(await send(ws,target,{'seek':23}),'denied')
        self.assertEqual(await send(ws,new_target,{'seek':True}),'denied')
        fixture.router.ignore = True
        self.assertEqual(await send(ws,new_target,{'seek':23}),'unknown')
        self.assertIsNone(binding.readback)
        self.assertEqual(await send(ws,new_target,{'seek':23},13),'denied')
        self.assertEqual(len(fixture.router.effects),3)
        fixture.router.ignore = False
        target, binding = publish(SEEK)
        ws = await connect(display=offer)
        fixture.router.on_properties = lambda: self.controls.revoke(digest)
        self.assertNotEqual(await send(ws,target,{'seek':45}),'confirmed')
        self.assertIsNone(binding.readback)
        self.assertEqual(len(fixture.router.effects),3)
        fixture.router.on_properties = lambda: None
        target, binding = publish(SEEK)
        ws = await connect(display=offer)
        self.assertEqual(await send(ws,target,{'seek':45}),'confirmed')
        self.assertEqual(binding.readback.position,45)
        self.assertEqual(len(fixture.router.effects),4)
        observations = []
        def project_next(observed, outcome):
            observations.append((observed.position, outcome))
            return make_binding(SEEK,observed,project_next)

        target, binding = publish(SEEK,project_next)
        ws = await connect(display=offer,media_receipts=True)
        old = publications.current(digest)
        def expiry():
            return self.operator.db.execute('SELECT until FROM native_display WHERE digest=?',(digest,)).fetchone()[0]
        deadline = expiry()
        self.clock.now += 2
        async def submit(target,position):
            return await send(ws,target,{'seek':position},2**64-1,correlated=True)
        self.assertEqual(await submit(target,61),'confirmed')
        async def successor(previous):
            _, definition = display.decode_frame(await ws.receive_bytes(timeout=3))
            composition = json.loads(definition.definition_json)['meta']['ozma_ir']['composition']
            self.assertEqual(composition['observed_after'],previous)
            self.assertEqual(composition['media_action'],1)
            _, update = display.decode_frame(await ws.receive_bytes(timeout=3))
            self.assertEqual(update.sequence,1)
            self.assertEqual(update.definition_version,definition.version)
            self.assertEqual(update.values[0].unsigned,61)
            self.assertNotIn(b'private-',definition.definition_json)
            return definition.id
        fresh = await successor(target)
        self.assertNotEqual(target,fresh)
        self.assertEqual(expiry(),deadline)
        self.assertEqual(observations,[(61,'confirmed')])
        self.assertEqual(await submit(target,97),'denied')
        fixture.router.ignore = True
        self.assertEqual(await submit(fresh,97),'unknown')
        recovered = await successor(fresh)
        self.assertNotEqual(fresh,recovered)
        self.assertEqual(observations,[(61,'confirmed'),(61,'unknown')])
        self.assertEqual(len(fixture.router.effects),6)
        self.assertEqual(await submit(fresh,97),'denied')
        self.assertEqual(len(fixture.router.effects),6)
        with self.assertRaises(ValueError):
            publications.change('refresh',binding.snapshot(),expected=(digest,*old))
        self.assertEqual(expiry(),deadline)
        fixture.router.ignore = False
        # A competing owner update during projection must win, even if the
        # command has already been confirmed by the receiver.
        def changed(observed, outcome):
            publications.change('update', {'position':73})
            return make_binding(SEEK,observed)
        target, binding = publish(SEEK,changed)
        ws = await connect(display=offer)
        before = publications.current(digest)[0]
        self.assertEqual(await send(ws,target,{'seek':70}),'confirmed')
        _, update = display.decode_frame(await ws.receive_bytes(timeout=3))
        self.assertEqual(update.values[0].unsigned,73)
        self.assertEqual(publications.current(digest)[0],before)
        target, binding = publish(SEEK)
        ws = await connect(display=offer)
        self.clock.now += 60
        message = await ws.receive(timeout=3)
        while message.type == WSMsgType.BINARY:
            message = await ws.receive(timeout=3)
        self.assertEqual(message.data,1008)
        self.assertIsNone(binding.readback)
        self.assertEqual(self.owner.state()[0],0)

    async def test_paired_display_preview(self):
        from playwright.async_api import async_playwright, expect
        from controller.appliance_publish import Publications
        from controller.media_preview_assets import review_fixture
        from controller.tv_home import build_tv_home

        assets, scope, subject = self.enterContext(review_fixture())
        pw = await async_playwright().start()
        self.addAsyncCleanup(pw.stop)
        browser = await pw.firefox.launch()
        self.addAsyncCleanup(browser.close)
        page = await browser.new_page(ignore_https_errors=True)
        await page.goto(self.origin)
        await page.get_by_role('button', name='Request pairing').click()
        await expect(page.locator('output')).not_to_be_empty()
        self.operator.grant(await page.locator('output').inner_text(), 'remote', 60)
        await expect(page.locator('#screen')).to_contain_text('Ready')
        digest, = self.operator.db.execute("SELECT digest FROM timer_access WHERE role='remote'").fetchone()
        publications = Publications(self.operator)
        entry = assets.prepare_feature(scope, subject)
        cues = assets.prepare(scope, subject, 60)
        snapshot = build_tv_home('mixed', action_ids={'film':7,'stock':1}, audience='solo',
                                 media_for=lambda key: entry if key == 'film' else None)
        comp = snapshot['definition']['meta']['ozma_ir']['composition']
        comp['adjustments'] = {'7': {'previews': cues}}
        publications.change('publish', snapshot)
        generation, frame, _ = publications.current(digest)
        for item in (entry, cues[0]):
            self.bindings[digest, generation, item['asset']] = assets, scope, subject
        # The existing paired page receives the publication on its own socket.
        image = page.locator('#screen .ozma-feature img')
        await expect(image).to_be_visible(timeout=10000)
        await expect(page.locator('#connection')).to_have_text('View only')
        await page.keyboard.press('Enter')
        await page.evaluate('''async hash => {
          const {pairedPreviewResolver} = await import('/client.js');
          const resolveAsset = pairedPreviewResolver({hash:new Uint8Array(hash)});
          window.getPreview = async id => Array.from(await resolveAsset(id) || []);
        }''', list(display.decode_frame(frame)[1].hash))
        async def read(item):
            return bytes(await page.evaluate('id=>getPreview(id)',item['asset']))
        for item in (entry, cues[0]):
            self.assertEqual(await read(item), assets.resolve(scope, subject, item['asset']))
        self.assertEqual(await read(cues[1]), b'')
        unpublished = assets.prepare_feature(scope, subject)
        self.bindings[digest, generation, unpublished['asset']] = assets, scope, subject
        self.assertEqual(await read(unpublished), b'')
        publications.change('publish', snapshot)
        self.bindings[digest, generation+1, entry['asset']] = assets, scope, subject
        self.assertEqual(await read(entry), b'')
        publications.change('clear')
        await expect(page.locator('#screen')).to_contain_text('Ready')
        await expect(image).to_have_count(0)
        self.bindings[digest, generation+2, entry['asset']] = assets, scope, subject
        publications.change('publish', snapshot)
        await expect(image).to_be_visible(timeout=10000)
        self.operator.revoke('remote')
        await expect(image).to_have_count(0)
        await expect(page.locator('#definition-meta')).to_be_empty()
        self.assertEqual(self.owner.state()[0], 0)

    async def test_browser_pair_revoke(self):
        from playwright.async_api import async_playwright, expect

        pw = await async_playwright().start()
        self.addAsyncCleanup(pw.stop)
        browser = await pw.firefox.launch()
        self.addAsyncCleanup(browser.close)
        pages = []
        for role in ("touch", "remote"):
            page = await browser.new_page(
                ignore_https_errors=True, has_touch=role == "touch"
            )
            pages.append(page)
            await page.goto(self.origin)
            await page.get_by_role("button", name="Request pairing").click()
            await expect(page.locator("output")).not_to_be_empty()
            self.operator.grant(await page.locator("output").inner_text(), role, 60)
            await expect(page.locator("#screen")).to_contain_text("Ready")
            self.assertEqual(await page.evaluate("document.cookie"), "")
        touch, tv = pages
        await touch.get_by_role("button", name="Start 1 minute").tap()
        await expect(tv.locator("#screen")).to_contain_text("01:00")
        await tv.keyboard.press("Enter")
        await expect(touch.locator("#screen")).to_contain_text("02:00")
        await tv.reload()
        await expect(tv.locator("#screen")).to_contain_text("02:00")
        self.operator.revoke("remote")
        await expect(tv.get_by_role("button", name="Request pairing")).to_be_enabled()
        await expect(tv.locator("#screen")).to_have_count(0)
        await touch.get_by_role("button", name="Cancel timer").tap()
        await expect(touch.locator("#screen")).to_contain_text("Cancelled")
        self.clock.now += 60
        await expect(
            touch.get_by_role("button", name="Request pairing")
        ).to_be_enabled()
        self.assertEqual(self.owner.state(), (3, "Cancelled", 0))


class BrowserTest(unittest.IsolatedAsyncioTestCase):
    async def serve(self, port=0):
        self.owner = TimerOwner(self.db, self.clock)
        runner = web.AppRunner(
            create_app(
                self.owner,
                lease_seconds=120,
                allow_input=lambda source: source in self.allowed,
            )
        )
        await runner.setup()
        await web.TCPSite(runner, "127.0.0.1", port).start()
        self.runner = runner
        self.port = runner.addresses[0][1]

    async def asyncSetUp(self):
        from playwright.async_api import async_playwright

        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.db = Path(tmp.name) / "owner.db"
        self.clock = Clock()
        self.allowed = {"touch", "remote"}
        await self.serve()
        self.addAsyncCleanup(self.stop_server)
        pw = await async_playwright().start()
        self.addAsyncCleanup(pw.stop)
        browser = await pw.firefox.launch()
        self.addAsyncCleanup(browser.close)
        self.touch = await browser.new_page(
            has_touch=True, viewport={"width": 375, "height": 800}
        )
        self.tv = await browser.new_page()
        self.errors = []
        self.frames = []
        self.definitions = []
        self.receipts = []
        self.drop = False
        self.lose_ack = False
        await self.tv.route_web_socket("**/ws", self.intercept)
        for page, mode in [(self.tv, "remote"), (self.touch, "touch")]:
            page.on("pageerror", lambda error: self.errors.append(error))
            await page.goto(f"http://127.0.0.1:{self.port}/?mode={mode}")
            await self.visible(page, "Ready")

    async def stop_server(self):
        await self.runner.cleanup()

    def intercept(self, client):
        server = self.server = client.connect_to_server()

        def upstream(data):
            if isinstance(data, bytes):
                self.frames.append(data)
            server.send(data)

        def downstream(data):
            if isinstance(data, str):
                result = json.loads(data).get("result")
                if result:
                    self.receipts.append(result)
                    if self.lose_ack:
                        self.lose_ack = False
                        server.send(self.frames[-1])
                        return
            elif data[0] == display.TAG_DEFINITION:
                self.definitions.append(data)
            elif data[0] == self.drop:
                self.drop = False
                return
            client.send(data)

        client.on_message(upstream)
        server.on_message(downstream)

    async def visible(self, page, text):
        from playwright.async_api import expect

        await expect(page.locator("#screen")).to_contain_text(text)
        await expect(page.locator("#screen")).to_be_visible()
        self.assertFalse(self.errors)

    def journal(self):
        return [
            row[0]
            for row in self.owner.db.execute(
                "SELECT action FROM journal ORDER BY revision"
            )
        ]

    async def test_withdraw_input_and_display_only(self):
        from playwright.async_api import expect

        self.allowed.remove("remote")
        renew = self.tv.get_by_role("button", name="Enable input")
        await expect(renew).to_be_focused()
        await renew.click()
        await self.touch.get_by_role("button", name="Start 1 minute").tap()
        await self.visible(self.tv, "01:00")
        await expect(renew).to_be_visible()
        await self.tv.goto(f"http://127.0.0.1:{self.port}/?mode=display")
        await self.visible(self.tv, "01:00")
        await expect(renew).to_be_hidden()
        await expect(
            self.tv.get_by_role("button", name="Add 1 minute")
        ).to_be_disabled()
        await self.tv.keyboard.press("Enter")
        self.clock.now += 1
        await self.visible(self.tv, "00:59")
        self.assertEqual(self.frames, [])
        self.assertEqual(self.journal(), ["start"])

    async def test_two_presentations(self):
        import asyncio

        from playwright.async_api import expect

        tv, touch = self.tv, self.touch
        start = touch.get_by_role("button", name="Start 1 minute")
        await touch.add_style_tag(content="html {font-size:200%}")
        await start.tap()
        await self.visible(tv, "01:00")
        self.assertTrue(await touch.evaluate("document.body.scrollWidth <= innerWidth"))
        extend = tv.get_by_role("button", name="Add 1 minute")
        await expect(extend).to_be_focused()
        self.assertEqual(
            await extend.evaluate("e => getComputedStyle(e).outlineStyle"), "solid"
        )
        await tv.keyboard.press("ArrowRight")
        await expect(tv.get_by_role("button", name="Cancel timer")).to_be_focused()
        await tv.keyboard.press("ArrowLeft")
        for key in ["Home", "BrowserBack", "Escape"]:
            self.assertTrue(
                await tv.evaluate(
                    "key => document.dispatchEvent(new KeyboardEvent('keydown', {key,cancelable:true}))",
                    key,
                )
            )
        self.lose_ack = True
        await tv.keyboard.down("Enter")
        await self.visible(touch, "02:00")
        await tv.keyboard.down("Enter")
        await tv.keyboard.up("Enter")
        await self.visible(tv, "02:00")
        self.assertEqual(len(self.frames), 1)
        tag, event = display.decode_frame(self.frames[0])
        self.assertEqual(tag, display.TAG_INTERACTION_EVENT)
        event.action.params = b'{"revision":2,"version":0}'
        event.action.idempotency_key = 42
        self.server.send(display.encode_frame(tag, event))
        async with asyncio.timeout(5):
            while len(self.receipts) < 3:
                await asyncio.sleep(0.01)
        self.assertEqual(self.receipts, ["applied", "duplicate", "invalid"])
        self.assertEqual(self.journal(), ["start", "extend"])
        self.drop = display.TAG_DATA_UPDATE
        async with asyncio.timeout(5):
            while len(self.definitions) < 2:
                await asyncio.sleep(0.01)
        await self.visible(tv, "02:00")
        self.assertEqual(self.definitions[0], self.definitions[1])
        self.drop = display.TAG_DEFINITION_PATCH
        self.owner.refresh_definition()
        async with asyncio.timeout(5):
            while len(self.definitions) < 3:
                await asyncio.sleep(0.01)
        self.assertFalse(self.drop)
        self.assertEqual(display.decode_frame(self.definitions[-1])[1].version, 2)
        await self.visible(tv, "02:00")
        await self.visible(touch, "02:00")
        await tv.evaluate("window.dispatchEvent(new PageTransitionEvent('pagehide'))")
        await expect(tv.locator("#screen")).to_be_hidden()
        self.clock.now += 1
        await self.visible(touch, "01:59")
        await tv.evaluate("window.dispatchEvent(new PageTransitionEvent('pageshow'))")
        await self.visible(tv, "01:59")
        await tv.context.set_offline(True)
        await expect(tv.locator("#screen")).to_be_hidden()
        await tv.keyboard.press("Enter")
        await touch.get_by_role("button", name="Cancel timer").tap()
        await self.visible(touch, "Cancelled")
        self.clock.now += 121
        await tv.context.set_offline(False)
        await self.visible(tv, "Cancelled")
        await expect(tv.get_by_role("button", name="Enable input")).to_be_focused()
        await self.stop_server()
        await expect(touch.locator("#screen")).to_be_hidden()
        await self.serve(self.port)
        await self.visible(tv, "Cancelled")
        await self.visible(touch, "Cancelled")
        await expect(extend).to_be_disabled()
        await tv.keyboard.press("Enter")
        await expect(tv.get_by_role("button", name="Start 1 minute")).to_be_focused()
        self.assertEqual(len(self.frames), 1)
        self.assertEqual(self.journal(), ["start", "extend", "cancel"])
        await tv.keyboard.press("Enter")
        await self.visible(touch, "01:00")
        self.clock.now += 60
        for page in (tv, touch):
            await self.visible(page, "Expired")
        self.assertEqual(
            self.journal(), ["start", "extend", "cancel", "start", "expire"]
        )
