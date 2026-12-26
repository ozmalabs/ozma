# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import json
import tempfile
import unittest
from pathlib import Path

from aiohttp import web

from controller.appliance_timer import TimerOwner, create_app, display


class Clock:
    now = 1000

    def __call__(self):
        return self.now


class OwnerTest(unittest.TestCase):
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
