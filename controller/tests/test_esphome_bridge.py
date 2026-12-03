import asyncio
import json
import os
import stat
import tempfile
import unittest
from pathlib import Path
from fastapi import FastAPI, HTTPException
from fastapi.testclient import TestClient

from controller.esphome_bridge import (
    AioEsphomeNativeApiClient, DeviceStatus, Entity, ReadOnlyBridge, _validate_action,
)
from controller.esphome_bridge_api import build_router


class FakeClient:
    def __init__(self, credential, fail=False):
        self.credential = credential
        self.fail = fail
        self.closed = False
        self.callback = None
        self.commands = []
        self.command_error = None
        self.emit_state_on_command = False

    async def connect(self):
        if self.fail:
            raise ConnectionError("offline")

    async def discover(self):
        return [
            Entity("sensor:temp", "sensor", "Temperature", 20),
            Entity("switch:7", "switch", "Relay", False),
            Entity("number:8", "number", "Level", 5, min_value=0, max_value=10, step=1),
            Entity("button:9", "button", "Reset"),
        ]

    async def subscribe(self, callback):
        self.callback = callback

    async def close(self):
        self.closed = True

    async def command(self, entity, value=None):
        self.commands.append((entity.key, value))
        if self.command_error:
            raise self.command_error
        if self.emit_state_on_command and self.callback and entity.family != "button":
            self.callback(entity.key, value)


class SensorInfo:
    key = 7
    name = "Temperature"


class SwitchInfo:
    key = 7
    name = "Relay"


class NumberInfo:
    key = 8
    name = "Level"
    min_value = 0
    max_value = 10
    step = 1


class ButtonInfo:
    key = 9
    name = "Reset"


class SensorState:
    key = 7
    state = 21.5


class FakeNativeApi:
    def __init__(self, *_args):
        self.callback = None
        self.closed = False

    async def connect(self, login=True):
        assert login

    async def list_entities_services(self):
        return [SensorInfo(), SwitchInfo(), NumberInfo(), ButtonInfo()], []

    def subscribe_states(self, callback):
        self.callback = callback

    def switch_command(self, key, state):
        self.command = ("switch", key, state)

    def number_command(self, key, state):
        self.command = ("number", key, state)

    def button_command(self, key):
        self.command = ("button", key)

    def disconnect(self):
        self.closed = True


class BridgeTests(unittest.TestCase):
    def test_admin_enrollment_read_status_and_redacted_credential(self):
        bridge = ReadOnlyBridge(lambda *_: FakeClient("secret"))

        def require_scope(request, needed):
            if request.headers.get("x-test-scope") != needed:
                raise HTTPException(403, "forbidden")

        app = FastAPI()
        app.include_router(build_router(bridge, require_scope=require_scope))
        client = TestClient(app)
        payload = {
            "device_id": "lab-sensor",
            "address": "192.0.2.20",
            "credential": "top-secret",
            "port": 6054,
        }
        denied = client.post("/api/v1/esphome/devices", json=payload)
        self.assertEqual(denied.status_code, 403)
        created = client.post(
            "/api/v1/esphome/devices", json=payload, headers={"x-test-scope": "admin"}
        )
        self.assertEqual(created.status_code, 201)
        self.assertNotIn("credential", created.text)
        connected = client.post(
            "/api/v1/esphome/devices/lab-sensor/connect",
            headers={"x-test-scope": "admin"},
        )
        self.assertEqual(connected.status_code, 200)
        status = client.get(
            "/api/v1/esphome/devices/lab-sensor", headers={"x-test-scope": "read"}
        )
        self.assertEqual(status.status_code, 200)
        self.assertNotIn("top-secret", status.text)
        self.assertEqual(status.json()["entities"][0]["key"], "sensor:temp")
        self.assertEqual(status.json()["port"], 6054)
        self.assertEqual(
            client.post("/api/v1/esphome/devices/lab-sensor/control/toggle").status_code,
            404,
        )

    def test_aioesphomeapi_transport_discovers_and_subscribes_read_only(self):
        clients = []

        def factory(*args):
            client = FakeNativeApi(*args)
            clients.append(client)
            return client

        api = AioEsphomeNativeApiClient("192.0.2.9", "secret", client_factory=factory)
        updates = []

        async def run():
            await api.connect()
            entities = await api.discover()
            await api.subscribe(lambda key, value: updates.append((key, value)))
            clients[0].callback(SensorState())
            await api.close()
            return entities

        entities = asyncio.run(run())
        self.assertEqual(entities[0].key, "sensor:7")
        self.assertEqual(updates, [("sensor:7", 21.5)])
        self.assertTrue(clients[0].closed)

    def test_enroll_discover_update_disconnect_and_reconnect(self):
        made = []

        def factory(address, credential, port):
            client = FakeClient(credential)
            client.endpoint = (address, credential, port)
            made.append(client)
            return client

        bridge = ReadOnlyBridge(factory)
        bridge.enroll("living-room", "192.0.2.4", "secret", 6054)
        status = asyncio.run(bridge.connect("living-room"))
        self.assertEqual(status["status"], "connected")
        self.assertEqual(status["port"], 6054)
        self.assertEqual(made[0].endpoint, ("192.0.2.4", "secret", 6054))
        self.assertEqual(status["entities"][0].key, "sensor:temp")
        made[0].callback("sensor:temp", 21)
        self.assertEqual(bridge.status("living-room")["entities"][0].state, 21)
        asyncio.run(bridge.disconnect("living-room"))
        self.assertEqual(bridge.status("living-room")["status"], DeviceStatus.STALE)
        asyncio.run(bridge.reconnect("living-room"))
        self.assertTrue(made[0].closed)
        self.assertEqual(bridge.status("living-room")["status"], DeviceStatus.CONNECTED)
        self.assertNotIn("secret", repr(bridge.status("living-room")))

    def test_enrollment_persists_credentials_and_port_across_restart(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "state" / "enrollments.json"
            made = []

            def factory(address, credential, port):
                made.append((address, credential, port))
                return FakeClient(credential)

            first = ReadOnlyBridge(factory, enrollment_store_path=path)
            first.enroll("living-room", "192.0.2.4", "private-secret", 6054)
            second = ReadOnlyBridge(factory, enrollment_store_path=path)
            self.assertEqual(second.status("living-room")["status"], "disconnected")
            self.assertEqual(second.status("living-room")["port"], 6054)
            self.assertNotIn("private-secret", repr(second.status("living-room")))
            status = asyncio.run(second.reconnect("living-room"))
            self.assertEqual(status["status"], "connected")
            self.assertEqual(made, [("192.0.2.4", "private-secret", 6054)])
            self.assertNotIn("private-secret", str(status))

    def test_adding_enrollment_preserves_live_state_for_unchanged_devices(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "state" / "enrollments.json"
            bridge = ReadOnlyBridge(lambda *_: FakeClient("secret"), enrollment_store_path=path)
            bridge.enroll("first", "192.0.2.1", "one")
            asyncio.run(bridge.connect("first"))
            bridge.update("first", "sensor:temp", 23)
            bridge.enroll("second", "192.0.2.2", "two")
            self.assertEqual(bridge.status("first")["status"], "connected")
            self.assertEqual(bridge.status("first")["entities"][0].state, 23)

    @unittest.skipIf(os.name != "posix", "private POSIX mode checks")
    def test_enrollment_store_and_lock_are_private_regular_files(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "state" / "enrollments.json"
            bridge = ReadOnlyBridge(lambda *_: FakeClient("secret"), enrollment_store_path=path)
            bridge.enroll("lab", "192.0.2.7", "credential")
            self.assertEqual(stat.S_IMODE(path.parent.stat().st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            lock_path = path.with_name(path.name + ".lock")
            self.assertTrue(stat.S_ISREG(lock_path.lstat().st_mode))
            self.assertEqual(stat.S_IMODE(lock_path.stat().st_mode), 0o600)

    def test_corrupt_or_symlinked_enrollment_store_fails_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            parent = Path(directory) / "state"
            parent.mkdir(mode=0o700)
            path = parent / "enrollments.json"
            path.write_text("{not-json", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "corrupt"):
                ReadOnlyBridge(lambda *_: FakeClient("secret"), enrollment_store_path=path)

            path.unlink()
            target = parent / "outside.json"
            target.write_text(json.dumps({"version": 1, "devices": []}), encoding="utf-8")
            path.symlink_to(target)
            with self.assertRaisesRegex(ValueError, "unsafe"):
                ReadOnlyBridge(lambda *_: FakeClient("secret"), enrollment_store_path=path)

            path.unlink()
            path.write_bytes(b" " * (128 * 1024 + 1))
            with self.assertRaisesRegex(ValueError, "size limit"):
                ReadOnlyBridge(lambda *_: FakeClient("secret"), enrollment_store_path=path)

    def test_enrollment_persistence_failure_does_not_partially_cache_device(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "state" / "enrollments.json"
            bridge = ReadOnlyBridge(lambda *_: FakeClient("secret"), enrollment_store_path=path)

            def fail_persist(_records):
                raise OSError("simulated disk failure")

            bridge._persist_enrollment_store = fail_persist
            with self.assertRaises(OSError):
                bridge.enroll("lab", "192.0.2.7", "secret")
            self.assertEqual(bridge._enrollments, {})
            with self.assertRaises(KeyError):
                bridge.status("lab")

    def test_reconnect_attempt_bound(self):
        bridge = ReadOnlyBridge(lambda *_: FakeClient("", fail=True))
        bridge.enroll("x", "device", "secret")
        with self.assertRaises(ConnectionError):
            asyncio.run(bridge.reconnect("x", attempts=2))
        with self.assertRaises(ValueError):
            asyncio.run(bridge.reconnect("x", attempts=6))

    def test_native_api_action_methods_target_switch_number_and_button(self):
        clients = []

        def factory(*args):
            client = FakeNativeApi(*args)
            clients.append(client)
            return client

        api = AioEsphomeNativeApiClient("192.0.2.9", "secret", client_factory=factory)

        async def run():
            await api.connect()
            entities = {entity.family: entity for entity in await api.discover()}
            await api.command(entities["switch"], True)
            self.assertEqual(clients[0].command, ("switch", 7, True))
            await api.command(entities["number"], 6.0)
            self.assertEqual(clients[0].command, ("number", 8, 6.0))
            await api.command(entities["button"])
            self.assertEqual(clients[0].command, ("button", 9))

        asyncio.run(run())

    def test_entity_grants_validate_and_deduplicate_actions(self):
        made = []

        def factory(*_):
            client = FakeClient("secret")
            made.append(client)
            return client

        bridge = ReadOnlyBridge(factory)
        bridge.enroll("lab", "192.0.2.7", "secret")
        asyncio.run(bridge.connect("lab"))

        def require_scope(request, needed):
            if request.headers.get("x-test-scope") != needed:
                raise HTTPException(403, "forbidden")
            return type("Principal", (), {"user_id": "operator"})()

        app = FastAPI()
        app.include_router(build_router(bridge, require_scope=require_scope))
        client = TestClient(app)
        path = "/api/v1/esphome/devices/lab/entities/switch:7/action"
        denied = client.post(path, json={"state": True}, headers={"idempotency-key": "denied-1"})
        self.assertEqual(denied.status_code, 403)
        self.assertEqual(made[0].commands, [])

        headers = {
            "x-test-scope": "esphome.action:lab:switch:7",
            "idempotency-key": "switch-1",
        }
        invalid = client.post(path, json={"state": "on"}, headers=headers)
        self.assertEqual(invalid.status_code, 422)
        self.assertEqual(made[0].commands, [])

        allowed = client.post(path, json={"state": True}, headers=headers)
        self.assertEqual(allowed.status_code, 200)
        self.assertEqual(allowed.json()["command_status"], "sent")
        self.assertFalse(allowed.json()["state_confirmed"])
        replay = client.post(path, json={"state": True}, headers=headers)
        self.assertEqual(replay.json(), allowed.json())
        changed = client.post(path, json={"state": False}, headers=headers)
        self.assertEqual(changed.status_code, 409)
        self.assertEqual(made[0].commands, [("switch:7", True)])

        number_headers = {
            "x-test-scope": "esphome.action:lab:number:8",
            "idempotency-key": "number-1",
        }
        out_of_range = client.post(
            "/api/v1/esphome/devices/lab/entities/number:8/action",
            json={"value": 11}, headers=number_headers,
        )
        self.assertEqual(out_of_range.status_code, 422)
        self.assertEqual(len(made[0].commands), 1)
        off_step = client.post(
            "/api/v1/esphome/devices/lab/entities/number:8/action",
            json={"value": 5.5}, headers={**number_headers, "idempotency-key": "number-2"},
        )
        self.assertEqual(off_step.status_code, 422)
        self.assertEqual(len(made[0].commands), 1)

    def test_number_step_tolerance_and_invalid_step_metadata(self):
        stepped = Entity("number:1", "number", "Fine", min_value=0, max_value=1, step=0.1)
        self.assertAlmostEqual(_validate_action(stepped, 0.3), 0.3)
        with self.assertRaises(ValueError):
            _validate_action(stepped, 0.35)
        # Invalid upstream step metadata is ignored safely, rather than
        # disabling an otherwise bounded number entity.
        self.assertEqual(
            _validate_action(
                Entity("number:2", "number", "Bad step", min_value=0, max_value=10, step=0),
                5,
            ),
            5.0,
        )

    def test_lost_command_ack_is_uncertain_and_duplicate_is_not_resent(self):
        made = []

        def factory(*_):
            client = FakeClient("secret")
            client.command_error = TimeoutError("lost acknowledgement")
            made.append(client)
            return client

        ledger_dir = tempfile.TemporaryDirectory()
        ledger_path = f"{ledger_dir.name}/actions.json"
        bridge = ReadOnlyBridge(factory, action_ledger_path=ledger_path)
        bridge.enroll("lab", "192.0.2.7", "secret")
        asyncio.run(bridge.connect("lab"))
        first = asyncio.run(bridge.action(
            "lab", "switch:7", True, caller_id="operator", request_id="lost-1"
        ))
        second = asyncio.run(bridge.action(
            "lab", "switch:7", True, caller_id="operator", request_id="lost-1"
        ))
        self.assertEqual(first["command_status"], "unknown")
        self.assertFalse(first["state_confirmed"])
        self.assertEqual(second, first)
        self.assertEqual(made[0].commands, [("switch:7", True)])
        restarted = ReadOnlyBridge(factory, action_ledger_path=ledger_path)
        restarted.enroll("lab", "192.0.2.7", "secret")
        asyncio.run(restarted.connect("lab"))
        after_restart = asyncio.run(restarted.action(
            "lab", "switch:7", True, caller_id="operator", request_id="lost-1"
        ))
        self.assertEqual(after_restart, first)
        self.assertEqual(len(made[0].commands), 1)
        self.assertEqual(len(made[1].commands), 0)
        ledger_dir.cleanup()

    def test_two_bridge_instances_share_request_lock_and_send_once(self):
        made = []

        def factory(*_):
            client = FakeClient("secret")
            made.append(client)
            return client

        ledger_dir = tempfile.TemporaryDirectory()
        ledger_path = f"{ledger_dir.name}/actions.json"
        first = ReadOnlyBridge(factory, action_ledger_path=ledger_path)
        second = ReadOnlyBridge(factory, action_ledger_path=ledger_path)
        for bridge in (first, second):
            bridge.enroll("lab", "192.0.2.7", "secret")

        async def run():
            await asyncio.gather(first.connect("lab"), second.connect("lab"))
            return await asyncio.gather(
                first.action("lab", "switch:7", True, caller_id="operator", request_id="shared-1"),
                second.action("lab", "switch:7", True, caller_id="operator", request_id="shared-1"),
            )

        first_result, second_result = asyncio.run(run())
        self.assertEqual(first_result, second_result)
        self.assertEqual(sum(len(client.commands) for client in made), 1)
        ledger_dir.cleanup()

    def test_action_lock_files_are_bounded_and_invalid_calls_create_none(self):
        made = []

        def factory(*_):
            client = FakeClient("secret")
            made.append(client)
            return client

        ledger_dir = tempfile.TemporaryDirectory()
        ledger_path = f"{ledger_dir.name}/actions.json"
        bridge = ReadOnlyBridge(factory, action_ledger_path=ledger_path)
        bridge.enroll("lab", "192.0.2.7", "secret")
        asyncio.run(bridge.connect("lab"))

        for index in range(100):
            with self.assertRaises((KeyError, ValueError)):
                asyncio.run(bridge.action(
                    "missing", "switch:7", True, caller_id=f"caller-{index}",
                    request_id=f"invalid-{index}",
                ))
        self.assertEqual(list(Path(ledger_dir.name).glob("*.action-lock-*")), [])

        # A full action ledger rejects new requests, while repeated unique
        # request IDs still share the fixed per-device lock inode.
        bridge._action_records = {
            ("seed", "lab", "switch:7", f"seed-{index}"): (
                "('switch', True)", {"command_status": "unknown"}
            )
            for index in range(8192)
        }
        bridge._persist_action_ledger()
        for index in range(10):
            with self.assertRaises(ConnectionError):
                asyncio.run(bridge.action(
                    "lab", "switch:7", True, caller_id=f"caller-{index}",
                    request_id=f"full-{index}",
                ))
        lock_files = list(Path(ledger_dir.name).glob("*.action-lock-*"))
        self.assertEqual(len(lock_files), 1)
        self.assertEqual(made[0].commands, [])
        ledger_dir.cleanup()

    def test_disconnect_during_command_reports_uncertain_and_stale(self):
        bridge = ReadOnlyBridge(lambda *_: FakeClient("secret", fail=False))
        bridge.enroll("lab", "192.0.2.7", "secret")
        asyncio.run(bridge.connect("lab"))
        client = bridge._clients["lab"]
        client.command_error = ConnectionError("disconnect during write")
        result = asyncio.run(bridge.action(
            "lab", "switch:7", True, caller_id="operator", request_id="disconnect-1"
        ))
        self.assertEqual(result["command_status"], "unknown")
        self.assertEqual(bridge.status("lab")["status"], DeviceStatus.STALE)

    def test_action_reports_state_only_after_subscription_update(self):
        clients = []

        def factory(*_):
            client = FakeClient("secret")
            client.emit_state_on_command = True
            clients.append(client)
            return client

        bridge = ReadOnlyBridge(factory)
        bridge.enroll("lab", "192.0.2.7", "secret")
        asyncio.run(bridge.connect("lab"))
        result = asyncio.run(bridge.action(
            "lab", "switch:7", True, caller_id="operator", request_id="confirm-1"
        ))
        self.assertEqual(result["command_status"], "sent")
        self.assertTrue(result["state_confirmed"])
        self.assertIs(result["observed_state"], True)
        button = asyncio.run(bridge.action(
            "lab", "button:9", None, caller_id="operator", request_id="button-1"
        ))
        self.assertEqual(button["command_status"], "sent")
        self.assertFalse(button["state_confirmed"])


if __name__ == "__main__":
    unittest.main()
