import asyncio
import json
import os
from pathlib import Path
import sys

from aiohttp import web

from controller import home_assistant_observer


def test_scoped_observer_replaces_state_on_reconnect(monkeypatch):
    async def exercise():
        connections = 0
        finished = asyncio.Event()
        output = asyncio.Queue()
        entity = "sensor.observed"

        def emit(line, *, flush):
            output.put_nowait(line)

        monkeypatch.setattr(home_assistant_observer, "print", emit, raising=False)

        async def websocket(request):
            nonlocal connections
            connections += 1
            socket = web.WebSocketResponse()
            await socket.prepare(request)
            await socket.send_json({"type": "auth_required", "ha_version": "2026.12.0"})
            assert await socket.receive_json() == {"type": "auth", "access_token": "test-token"}
            await socket.send_json({"type": "auth_ok"})
            assert await socket.receive_json() == {
                "id": 1, "type": "subscribe_entities", "entity_ids": [entity],
            }
            await socket.send_json({"id": 1, "type": "result", "success": True})
            initial = {
                entity: {"s": "off", "lc": 1, "a": {"private": "value"}, "c": "private-context"},
                "sensor.unselected": {"s": "on", "lc": 1},
            }
            await socket.send_json({"id": 1, "type": "event", "event": {
                "a": initial if connections == 1 else {},
            }})
            if connections == 1:
                await socket.send_json({"id": 1, "type": "event", "event": {
                    "c": {entity: {"+": {"s": "on", "lc": 2}}},
                }})
            else:
                # Leave the replacement stream open until the consumer stops.
                await socket.send_json({"id": 1, "type": "event", "event": {"r": [entity]}})
                await socket.receive()
                finished.set()
            return socket

        app = web.Application()
        app.router.add_get("/api/websocket", websocket)
        runner = web.AppRunner(app)
        await runner.setup()
        try:
            site = web.TCPSite(runner, "127.0.0.1", 0)
            await site.start()
            port = runner.addresses[0][1]
            observer = home_assistant_observer.HomeAssistantObserver(
                f"http://127.0.0.1:{port}", "test-token", "home", [entity]
            )
            task = asyncio.create_task(home_assistant_observer.stream(observer, watch=True))
            try:
                async with asyncio.timeout(5):
                    return [await output.get() for _ in range(5)]
            finally:
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)
                await asyncio.wait_for(finished.wait(), 1)
        finally:
            await runner.cleanup()

    # Pin the source records for the SDK scoped-observation mapping. The
    # consumer supplies generation; the observer has no registry evidence.
    initial = {
        "entity_id": "sensor.observed", "state": "off",
        "last_changed": "1970-01-01T00:00:01+00:00", "last_updated": "1970-01-01T00:00:01+00:00",
    }
    snapshot = {"kind": "snapshot", "instance": "home", "version": "2026.12.0", "states": [initial]}
    change = {
        "kind": "state_changed", "instance": "home", "entity_id": "sensor.observed",
        "state": initial | {
            "state": "on", "last_changed": "1970-01-01T00:00:02+00:00",
            "last_updated": "1970-01-01T00:00:02+00:00",
        },
    }
    assert asyncio.run(exercise()) == [json.dumps(record) for record in (
        snapshot, change, {"kind": "disconnected", "instance": "home"},
        snapshot | {"states": []}, change | {"state": None},
    )]


def test_sdk_draft_cli_generations_and_provenance():
    async def exercise():
        connections = 0
        selected = "sensor.observed"

        async def websocket(request):
            nonlocal connections
            connections += 1
            attempt = connections
            socket = web.WebSocketResponse()
            await socket.prepare(request)
            greeting = {"type": "auth_required", "ha_version": "2026.12.0"}
            if attempt == 3:
                greeting.pop("ha_version")
            await socket.send_json(greeting)
            assert await socket.receive_json() == {"type": "auth", "access_token": "test-token"}
            if attempt == 1:
                await socket.send_json({"type": "auth_invalid"})
                return socket
            await socket.send_json({"type": "auth_ok"})
            assert await socket.receive_json() == {
                "id": 1, "type": "subscribe_entities", "entity_ids": [selected],
            }
            await socket.send_json({"id": 1, "type": "result", "success": True})
            spoofed = {"instance": "other", "generation": 99, "registry_id": "forged", "c": "private"}
            await socket.send_json({"id": 1, "type": "event", "event": {"a": {
                selected: {"s": "unavailable", "lc": 1, "a": spoofed, **spoofed},
                "sensor.unselected": {"s": "on", "lc": 1},
            } if attempt != 4 else {}}})
            if attempt == 2:
                await socket.send_json({"id": 1, "type": "event", "event": {"c": {
                    selected: {"+": {"s": "on", "lc": 2, **spoofed}},
                }}})
            if attempt == 4:
                await socket.send_json({"id": 1, "type": "event", "event": {"r": [selected]}})
                await socket.receive()
            return socket

        app = web.Application()
        app.router.add_get("/api/websocket", websocket)
        runner = web.AppRunner(app)
        await runner.setup()
        try:
            site = web.TCPSite(runner, "127.0.0.1", 0)
            await site.start()
            port = runner.addresses[0][1]
            process = await asyncio.create_subprocess_exec(
                sys.executable, "-m", "controller.home_assistant_observer",
                "--origin", f"http://127.0.0.1:{port}", "--instance", "home",
                "--entity", selected, "--watch", "--format", "sdk-draft",
                env=os.environ | {"OZMA_HA_TOKEN": "test-token"},
                stdout=asyncio.subprocess.PIPE,
            )
            try:
                async with asyncio.timeout(12):
                    lines = [await process.stdout.readline() for _ in range(5)]
                    return [json.loads(line) for line in lines]
            finally:
                if process.returncode is None:
                    process.terminate()
                await process.wait()
        finally:
            await runner.cleanup()

    records = asyncio.run(exercise())
    initial = {
        "entity_id": "sensor.observed", "state": "unavailable",
        "last_changed": "1970-01-01T00:00:01+00:00", "last_updated": "1970-01-01T00:00:01+00:00",
    }
    assert records == [
        {"kind": "snapshot", "instance": "home", "generation": 1, "version": "2026.12.0", "states": [initial]},
        {"kind": "state_changed", "instance": "home", "generation": 1, "entity_id": "sensor.observed",
         "state": initial | {"state": "on", "last_changed": "1970-01-01T00:00:02+00:00",
                             "last_updated": "1970-01-01T00:00:02+00:00"}},
        {"kind": "disconnected", "instance": "home", "generation": 1},
        {"kind": "snapshot", "instance": "home", "generation": 2, "version": "2026.12.0", "states": []},
        {"kind": "state_changed", "instance": "home", "generation": 2, "entity_id": "sensor.observed", "state": None},
    ]

    if sdk_root := os.environ.get("OZMA_SDK_ROOT"):
        from jsonschema import Draft202012Validator, FormatChecker

        schema = Path(sdk_root) / "spec/contracts/home-assistant-observation-draft-1.schema.json"
        validator = Draft202012Validator(json.loads(schema.read_text()), format_checker=FormatChecker(["date-time"]))
        for record in records:
            validator.validate(record)
