# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import json
import subprocess
import sys
import unittest
from pathlib import Path

from aiohttp import WSMsgType

from controller.appliance_publish import (
    MIME,
    Publications,
    compile_example,
    native_offer,
)
from controller.appliance_timer import display
from tests import test_appliance_timer as timer

RICH = Path(__file__).resolve().parents[1] / "ozma-appliance-native/examples/rich.json"
METHOD = {
    "id": "native-widgets",
    "location": "device",
    "accepts": [MIME],
    "interactions": ["buttons", "focus"],
}


def start(version=1):
    return display.encode_frame(
        "interaction_event",
        display.action_pb2.InteractionEvent(
            node_id=1,
            target_id="room-timer",
            action=display.action_pb2.ActionInvoke(
                action_id=1,
                idempotency_key=12,
                params_json=json.dumps({"version": version, "revision": 0}).encode(),
            ),
        ),
    )


class ExampleTest(unittest.TestCase):
    def test_offer(self):
        for change in [
            {"id": "browser-definition"},
            {"location": "host"},
            {"accepts": MIME},
            {"interactions": ["focus"]},
        ]:
            self.assertFalse(native_offer({"display": {"methods": [METHOD | change]}}))

    def test_document(self):
        example = json.loads(RICH.read_bytes())
        frame, update = compile_example(example)
        _, definition = display.decode_frame(frame)
        self.assertEqual(json.loads(definition.definition_json), example["definition"])
        self.assertEqual(
            definition.hash, display.definition_hash(example["definition"])
        )
        self.assertEqual(definition.actions[0].id, 8)
        self.assertEqual(definition.actions[0].params_schema_json, b"")
        self.assertEqual(update.values[2].real, 5.3)
        for values in [{"unknown": 1}, {"load": True}, {"load": -1}]:
            with self.assertRaises(ValueError):
                compile_example(example | {"values": values})
        example["definition"]["id"] = "room-timer"
        with self.assertRaises(ValueError):
            compile_example(example)


class PublishTest(unittest.IsolatedAsyncioTestCase):
    # Share the existing isolated HTTPS fixture without inheriting its test cases.
    setUp = timer.SecureTimerTest.setUp
    asyncSetUp = timer.SecureTimerTest.asyncSetUp
    client = timer.SecureTimerTest.client
    pair = timer.SecureTimerTest.pair

    async def connect(self, client):
        ws = await client.ws_connect("/ws", origin=self.origin, ssl=self.trust)
        self.addAsyncCleanup(ws.close)
        await ws.send_json(
            {
                "type": "register",
                "device_id": "remote",
                "protocol": "protobuf",
                "method": "browser-definition",
                "display": {"methods": [METHOD]},
            }
        )
        self.assertEqual(await ws.receive_json(), {"type": "registered"})
        return ws

    async def receive(self, ws, kind):
        for _ in range(8):
            msg = await ws.receive(timeout=2)
            if msg.type == WSMsgType.BINARY:
                tag, obj = display.decode_frame(msg.data)
                if kind != "receipt" and tag == display.tag_for(kind):
                    return obj
            elif msg.type == WSMsgType.TEXT and kind == "receipt":
                return json.loads(msg.data)["result"]
            else:
                self.fail(f"Unexpected message: {msg.type}")
        self.fail(f"Missing {kind}")

    async def test_switch_and_reject_stale_input(self):
        client = self.client()
        self.operator.grant(await self.pair(client), "remote", 60)
        pub = Publications(self.operator)
        ws = await self.connect(client)
        self.assertEqual((await self.receive(ws, "definition")).id, "room-timer")
        await self.receive(ws, "data_update")
        pub.change("publish", json.loads(RICH.read_bytes()), 10)
        await ws.send_bytes(start())
        self.assertEqual(await self.receive(ws, "receipt"), "denied")
        self.assertEqual((await self.receive(ws, "definition")).id, "mix-room")
        first = await self.receive(ws, "data_update")
        self.assertEqual(first.sequence, 1)
        self.assertEqual(first.values[0].unsigned, 81)
        pub.change("update", {"load": 17})
        await ws.send_bytes(start())
        self.assertEqual(await self.receive(ws, "receipt"), "denied")
        changed = await self.receive(ws, "data_update")
        self.assertEqual(changed.values[0].unsigned, 17)
        self.assertEqual(changed.values[3].text, "Studio A")
        pub.change("publish", json.loads(RICH.read_bytes()), 10)
        self.assertEqual((await self.receive(ws, "definition")).version, 2)
        self.assertEqual((await self.receive(ws, "data_update")).sequence, 1)
        browser = await timer.SecureTimerTest.register(self, client, "remote")
        await browser.receive_json()
        self.assertEqual((await self.receive(browser, "definition")).id, "room-timer")
        pub.change("clear")
        restored = await self.receive(ws, "definition")
        self.assertEqual(restored.id, "room-timer")
        self.assertGreater(restored.version, 1)
        self.assertEqual((await self.receive(ws, "data_update")).sequence, 1)
        await ws.send_bytes(start())
        self.assertEqual(await self.receive(ws, "receipt"), "invalid")
        self.assertEqual(self.owner.state()[0], 0)
        await ws.send_bytes(start(restored.version))
        self.assertEqual(await self.receive(ws, "receipt"), "applied")

    async def test_expiry_and_revoke(self):
        pub = Publications(self.operator)
        example = json.loads(RICH.read_bytes())
        with self.assertRaises(ValueError):
            pub.change("publish", example)
        client = self.client()
        self.operator.grant(await self.pair(client), "remote", 60)
        pub.change("publish", example, 5)
        ws = await self.connect(client)
        self.assertEqual((await self.receive(ws, "definition")).id, "mix-room")
        self.clock.now += 5
        self.assertEqual((await self.receive(ws, "definition")).id, "room-timer")
        with self.assertRaises(ValueError):
            pub.change("update", {"load": 2})
        pub.change("publish", example)
        self.assertEqual((await self.receive(ws, "definition")).id, "mix-room")
        self.operator.revoke("remote")
        self.assertIsNone(
            pub.db.execute("SELECT example FROM native_display").fetchone()
        )
        while (msg := await ws.receive(timeout=2)).type == WSMsgType.BINARY:
            pass
        self.assertEqual(msg.data, 1008)
        other = self.client()
        self.operator.grant(await self.pair(other), "remote", 60)
        replacement = await self.connect(other)
        self.assertEqual(
            (await self.receive(replacement, "definition")).id, "room-timer"
        )

    def test_cli(self):
        # Use wall time for the subprocess and its local grant.
        access = timer.TimerAccess(self.path)
        self.addCleanup(access.db.close)
        token, code = access.pair()
        access.grant(code, "remote", 60)
        pub = Publications(access)
        for op, raw in [
            ("publish", RICH.read_bytes()),
            ("update", b'{"ram":3}'),
            ("clear", b""),
        ]:
            subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "controller.appliance_publish",
                    "--grants",
                    self.path,
                    op,
                ],
                input=raw,
                check=True,
            )
            _, frame, data = pub.current(access.digest(token))
            self.assertEqual(frame is None, op == "clear")
            if op == "update":
                self.assertEqual(
                    display.data_pb2.DataUpdate.FromString(data).values[1].unsigned, 3
                )
