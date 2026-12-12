import asyncio

import pytest
import pytest_asyncio
from aiohttp import web

from controller import voice_home_assistant as ha


@pytest_asyncio.fixture
async def home_assistant():
    runners = []

    async def serve(handler):
        app = web.Application()
        app.router.add_route("*", "/{path:.*}", handler)
        runner = web.AppRunner(app)
        await runner.setup()
        runners.append(runner)
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        return f"http://127.0.0.1:{runner.addresses[0][1]}"

    yield serve

    for runner in runners:
        await runner.cleanup()


async def test_reads_only_target_state(home_assistant):
    async def handler(request):
        assert request.method == "GET"
        assert request.path == "/api/states/sensor.room_temperature"
        assert request.headers["Authorization"] == "Bearer test-token"
        return web.json_response({
            "entity_id": "sensor.room_temperature", "state": "21.5",
            "attributes": {"private": "unrelated"},
        })

    result = await ha.execute(
        origin=await home_assistant(handler), token="test-token",
        operation="read_state", entity_id="sensor.room_temperature",
    )
    assert result == "sensor.room_temperature is 21.5."


async def test_read_rejects_another_entity(home_assistant):
    async def handler(_request):
        return web.json_response({"entity_id": "sensor.other", "state": "private"})

    with pytest.raises(ha.HomeAssistantError, match="requested entity"):
        await ha.execute(
            origin=await home_assistant(handler), token="test-token",
            operation="read_state", entity_id="sensor.room_temperature",
        )


@pytest.mark.parametrize("operation, entity, readback, verification, states, feedback", [
    ("light.turn_on", "light.desk", "light.desk", {}, ["on"], "The light is on."),
    (
        "script.turn_on", "script.scene", "sensor.scene",
        {"verify_entity_id": "sensor.scene", "verify_state": "ready"},
        ["private pending value", "ready"],
        "Home Assistant accepted the script request, and I observed the expected state.",
    ),
])
async def test_write_uses_fixed_service_then_scoped_readback(
    home_assistant, monkeypatch, operation, entity, readback, verification, states, feedback,
):
    monkeypatch.setattr(ha, "_VERIFICATION_INTERVAL", 0)
    calls = []
    readback_states = iter(states)

    async def handler(request):
        calls.append((request.method, request.path))
        assert request.headers["Authorization"] == "Bearer test-token"
        if request.method == "POST":
            assert await request.json() == {"entity_id": entity}
            return web.json_response([{"state": "private service result"}])
        return web.json_response({"entity_id": readback, "state": next(readback_states)})

    result = await ha.execute(
        origin=await home_assistant(handler), token="test-token",
        operation=operation, entity_id=entity, **verification,
    )
    assert result == feedback
    assert calls == [("POST", f"/api/services/{operation.replace('.', '/')}")] + [
        ("GET", f"/api/states/{readback}") for _ in states
    ]


@pytest.mark.parametrize("options", [
    {"operation": "switch.turn_on"},
    {"entity_id": "light.desk/../ceiling"},
    {"entity_id": "switch.desk"},
    {"operation": "script.turn_on", "verify_entity_id": "sensor.status", "verify_state": "on"},
    {"operation": "script.turn_on", "entity_id": "script.scene"},
    {"operation": "script.turn_on", "entity_id": "script.scene", "verify_entity_id": "sensor.status"},
    {"operation": "script.turn_on", "entity_id": "script.scene", "verify_state": "on"},
    {"operation": "script.turn_on", "entity_id": "script.scene", "verify_entity_id": "bad", "verify_state": "on"},
    {"operation": "script.turn_on", "entity_id": "script.scene", "verify_entity_id": "sensor.status", "verify_state": ""},
    {"verify_entity_id": "sensor.status", "verify_state": "on"},
    {"token": ""},
    {"token": "token\r\nInjected: header"},
])
async def test_rejects_invalid_configuration_before_creating_client(monkeypatch, options):
    def unexpected_client(**_kwargs):
        pytest.fail("invalid configuration created a Home Assistant client")

    monkeypatch.setattr(ha.aiohttp, "ClientSession", unexpected_client)
    arguments = {
        "origin": "http://127.0.0.1:8123", "token": "test-token",
        "operation": "light.turn_on", "entity_id": "light.desk",
    }
    with pytest.raises(ha.HomeAssistantError):
        await ha.execute(**(arguments | options))


@pytest.mark.parametrize("origin", [
    "http://ha.example.test", "https://user:password@ha.example.test",
    "https://ha.example.test/path", "https://ha.example.test/path/../",
    "https://ha.example.test?", "https://ha.example.test#fragment",
    "https://ha.example.test:invalid", "https://", "file:///etc/hosts",
])
async def test_rejects_untrusted_origin(monkeypatch, origin):
    def unexpected_client(**_kwargs):
        pytest.fail("untrusted origin created a Home Assistant client")

    monkeypatch.setattr(ha.aiohttp, "ClientSession", unexpected_client)
    with pytest.raises(ha.HomeAssistantError) as error:
        await ha.execute(origin=origin, token="test-token", operation="read_state", entity_id="light.desk")
    assert origin not in str(error.value)


@pytest.mark.parametrize("operation", ["read_state", "light.turn_on"])
async def test_does_not_follow_redirects(home_assistant, operation):
    calls = []

    async def handler(request):
        calls.append(request.path)
        raise web.HTTPTemporaryRedirect("/unexpected")

    origin = await home_assistant(handler)
    if operation == "read_state":
        with pytest.raises(ha.HomeAssistantError):
            await ha.execute(origin=origin, token="test-token", operation=operation, entity_id="light.desk")
        assert calls == ["/api/states/light.desk"]
    else:
        result = await ha.execute(origin=origin, token="test-token", operation=operation, entity_id="light.desk")
        assert "couldn't confirm" in result
        assert calls == ["/api/services/light/turn_on", "/api/states/light.desk"]


@pytest.mark.parametrize("failed_method", ["POST", "GET"])
async def test_timeout_reports_uncertainty_without_replaying_write(home_assistant, monkeypatch, failed_method):
    monkeypatch.setattr(ha, "_REQUEST_TIMEOUT", 0.1)
    calls = []
    release = asyncio.Event()

    async def handler(request):
        calls.append(request.method)
        if request.method == failed_method:
            await release.wait()
        return web.json_response({"entity_id": "light.desk", "state": "on"})

    try:
        result = await ha.execute(
            origin=await home_assistant(handler), token="test-token",
            operation="light.turn_on", entity_id="light.desk",
        )
    finally:
        release.set()
    if failed_method == "POST":
        assert result == "I couldn't confirm whether Home Assistant carried out the request, but the light is on."
    else:
        assert "accepted the request" in result and "couldn't verify" in result
    assert calls == ["POST", "GET"]


@pytest.mark.parametrize("operation, entity, verification, expected_calls", [
    ("light.turn_on", "light.desk", {}, ["POST", "GET"]),
    (
        "script.turn_on", "script.scene",
        {"verify_entity_id": "sensor.scene", "verify_state": "ready"}, ["POST"],
    ),
])
async def test_lost_service_response_does_not_replay_post(
    home_assistant, operation, entity, verification, expected_calls,
):
    calls = []

    async def handler(request):
        calls.append(request.method)
        if request.method == "POST":
            assert await request.json() == {"entity_id": entity}
            request.transport.close()
            return web.Response()
        assert request.path == "/api/states/light.desk"
        return web.json_response({"entity_id": "light.desk", "state": "private wrong state"})

    result = await ha.execute(
        origin=await home_assistant(handler), token="test-token",
        operation=operation, entity_id=entity, **verification,
    )
    assert result == "I couldn't confirm whether Home Assistant carried out the request."
    assert calls == expected_calls


@pytest.mark.parametrize("status", [400, 401, 403, 404, 429])
async def test_rejection_does_not_disclose_response_or_readback(home_assistant, status):
    calls = []

    async def handler(request):
        calls.append(request.method)
        return web.Response(status=status, text="private rejection details")

    with pytest.raises(ha.HomeAssistantError, match="^Home Assistant rejected the request\\.$"):
        await ha.execute(
            origin=await home_assistant(handler), token="test-token",
            operation="light.turn_on", entity_id="light.desk",
        )
    assert calls == ["POST"]


@pytest.mark.parametrize("status", [408, 500, 502])
async def test_uncertain_status_uses_one_light_readback(home_assistant, status):
    calls = []

    async def handler(request):
        calls.append(request.method)
        if request.method == "POST":
            return web.Response(status=status, text="private error details")
        return web.json_response({"entity_id": "light.desk", "state": "on"})

    result = await ha.execute(
        origin=await home_assistant(handler), token="test-token",
        operation="light.turn_on", entity_id="light.desk",
    )
    assert result == "I couldn't confirm whether Home Assistant carried out the request, but the light is on."
    assert calls == ["POST", "GET"]


async def test_readback_mismatch_expires_without_disclosing_state(home_assistant, monkeypatch):
    monkeypatch.setattr(ha, "_VERIFICATION_TIMEOUT", 0.1)
    monkeypatch.setattr(ha, "_VERIFICATION_INTERVAL", 0.01)
    calls = []

    async def handler(request):
        calls.append(request.method)
        return web.json_response({"entity_id": "light.desk", "state": "private unexpected value"})

    result = await ha.execute(
        origin=await home_assistant(handler), token="test-token",
        operation="light.turn_on", entity_id="light.desk",
    )
    assert "couldn't verify" in result
    assert "private" not in result
    assert calls[0] == "POST" and calls[1:] and set(calls[1:]) == {"GET"}
