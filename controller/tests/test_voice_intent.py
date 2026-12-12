import asyncio
import json
from contextlib import asynccontextmanager

import pytest
from aiohttp import web

from controller import voice_intent
from controller.voice_intent import IntentError, resolve


PHRASES = {
    "private-blue-binding": ["Display the blue square", "Blue square, please"],
    "private-green-binding": ["Display the green square"],
}


@asynccontextmanager
async def serve_completion(handler):
    app = web.Application()
    app.router.add_post("/v1/chat/completions", handler)
    runner = web.AppRunner(app, handler_cancellation=True)
    await runner.setup()
    try:
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        yield f"http://127.0.0.1:{runner.addresses[0][1]}"
    finally:
        await runner.cleanup()


def completion(content, *, finish_reason="stop", **message_fields):
    return {"choices": [{
        "finish_reason": finish_reason,
        "message": {"role": "assistant", "content": content, **message_fields},
    }]}


def test_exact_match_wins_without_inference():
    assert asyncio.run(resolve(
        "  BLUE square,\t please! ", PHRASES, inference_origin="invalid",
    )) == "private-blue-binding"
    assert asyncio.run(resolve("display the green square", PHRASES)) == "private-green-binding"
    assert asyncio.run(resolve("could you display the blue square", PHRASES)) is None
    assert asyncio.run(resolve("…", PHRASES, inference_origin="invalid")) is None
    assert asyncio.run(resolve("blue", {"empty": [" ", "!"]}, inference_origin="invalid")) is None


def test_conflicting_phrases_raise_without_inference():
    with pytest.raises(IntentError, match="ambiguous"):
        asyncio.run(resolve("Choose BLUE!", {
            "first": ["choose blue", "Choose blue."], "second": [" choose  blue "],
        }, inference_origin="invalid"))


@pytest.mark.parametrize("path", ["", "/v1/"])
def test_qwen_request_and_opaque_binding_mapping(path):
    captured = []

    async def handler(request):
        captured.append((request.headers["Authorization"], await request.json()))
        return web.json_response(completion('{"selection":"candidate_2"}'))

    async def exercise():
        async with serve_completion(handler) as origin:
            return await resolve(
                "Show a square colored green", PHRASES, inference_origin=origin + path,
                inference_model="custom-qwen", inference_key="test-credential",
            )

    assert asyncio.run(exercise()) == "private-green-binding"
    [(authorization, payload)] = captured
    assert authorization == "Bearer test-credential"
    assert payload["model"] == "custom-qwen"
    assert "tools" not in payload
    assert json.loads(payload["messages"][1]["content"]) == {
        "utterance": "Show a square colored green",
        "candidates": {"candidate_1": PHRASES["private-blue-binding"],
                       "candidate_2": PHRASES["private-green-binding"]},
    }
    assert payload["response_format"]["json_schema"]["schema"]["properties"]["selection"]["enum"] == [
        "candidate_1", "candidate_2", "no_match", "clarify",
    ]
    serialized = json.dumps(payload)
    assert all(value not in serialized for value in [*PHRASES, "test-credential"])


@pytest.mark.parametrize(("payload", "error"), [
    (completion('{"selection":"no_match"}'), None),
    (completion('{"selection":"clarify"}'), "clarification"),
    (completion('{"selection":"private-blue-binding"}'), "selection"),
    (completion('{"selection":"candidate_3"}'), "selection"),
    (completion('{"selection":1}'), "response"),
    (completion('{"selection":"candidate_1","extra":true}'), "response"),
    (completion('{"selection":"no_match","selection":"candidate_1"}'), "response"),
    (completion('```json\n{"selection":"candidate_1"}\n```'), "response"),
    (completion('{"selection":"candidate_1"}', finish_reason="length"), "response"),
    (completion('{"selection":"candidate_1"}', tool_calls=[{"id": "call"}]), "response"),
    ({"choices": []}, "response"),
])
def test_rejects_unusable_inference(payload, error):
    async def handler(request):
        return web.json_response(payload)

    async def exercise():
        async with serve_completion(handler) as origin:
            return await resolve("show a square", PHRASES, inference_origin=origin)

    if error is None:
        assert asyncio.run(exercise()) is None
    else:
        with pytest.raises(IntentError, match=error):
            asyncio.run(exercise())


@pytest.mark.parametrize(("status", "error"), [(302, "HTTP 302"), (503, "HTTP 503"), (200, "failed")])
def test_provider_failures(status, error):
    async def handler(request):
        return web.Response(status=status, headers={"Location": "/v1/chat/completions"},
                            text="private provider content", content_type="application/json")

    async def exercise():
        async with serve_completion(handler) as origin:
            return await resolve("show a square", PHRASES, inference_origin=origin)

    with pytest.raises(IntentError, match=error) as exc:
        asyncio.run(exercise())
    assert "private provider content" not in str(exc.value)


def test_inference_timeout(monkeypatch):
    monkeypatch.setattr(voice_intent, "_INFERENCE_TIMEOUT", 0.05)

    async def handler(request):
        await asyncio.sleep(1)
        return web.json_response(completion('{"selection":"candidate_1"}'))

    async def exercise():
        async with serve_completion(handler) as origin:
            return await resolve("show a square", PHRASES, inference_origin=origin)

    with pytest.raises(IntentError, match="timed out"):
        asyncio.run(exercise())


def test_unavailable_inference_provider():
    async def handler(request):
        pytest.fail("The stopped provider should never receive a request")

    async def exercise():
        async with serve_completion(handler) as origin:
            pass
        return await resolve("show a square", PHRASES, inference_origin=origin)

    with pytest.raises(IntentError, match="Could not connect"):
        asyncio.run(exercise())


@pytest.mark.parametrize("origin", [
    "127.0.0.1:18021", "ftp://127.0.0.1", "http://user:secret@127.0.0.1",
    "http://127.0.0.1/v1?key=secret", "http://127.0.0.1/v1#fragment",
    "http://127.0.0.1/v1/chat/completions",
])
def test_invalid_origins_are_rejected(origin):
    with pytest.raises(IntentError, match="^Invalid voice inference origin$"):
        asyncio.run(resolve("show a square", PHRASES, inference_origin=origin))
