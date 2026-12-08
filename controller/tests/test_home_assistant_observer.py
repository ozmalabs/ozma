import asyncio
import json

from aiohttp import web

from controller import home_assistant_observer


def test_scoped_observer_replaces_state_on_reconnect(monkeypatch):
    async def exercise():
        connections = 0
        finished = asyncio.Event()
        output = asyncio.Queue()
        entity = "sensor.observed"

        def emit(line, *, flush):
            output.put_nowait(json.loads(line))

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

    snapshot, change, disconnected, replacement, removed = asyncio.run(exercise())
    # Pin the source records for the SDK scoped-observation mapping. The
    # consumer supplies generation; the observer has no registry evidence.
    initial = {
        "entity_id": "sensor.observed", "state": "off",
        "last_changed": "1970-01-01T00:00:01+00:00", "last_updated": "1970-01-01T00:00:01+00:00",
    }
    assert snapshot == {"kind": "snapshot", "instance": "home", "version": "2026.12.0", "states": [initial]}
    assert change == {
        "kind": "state_changed", "instance": "home", "entity_id": "sensor.observed",
        "state": initial | {
            "state": "on", "last_changed": "1970-01-01T00:00:02+00:00",
            "last_updated": "1970-01-01T00:00:02+00:00",
        },
    }
    assert disconnected == {"kind": "disconnected", "instance": "home"}
    assert replacement == snapshot | {"states": []}
    assert removed == change | {"state": None}
