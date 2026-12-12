import pytest
import httpx

from controller.intent_fulfillment import (
    Declaration, Intent, Operation, PlannerOffer, Proposal, Result, Status,
    bind_http_planner, declared_order, fulfill, provider_order,
)
from controller import voice_terminal
from controller import voice_display
from controller import voice_home_assistant


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome,evidence", [
    ("show-live-camera", "fresh-frames"),
    ("play-movie", "advancing-video"),
    ("observe-power", "fixture-watts"),
])
@pytest.mark.parametrize("named", [False, True])
async def test_matching_preserves_subject_evidence_and_named_source(outcome, evidence, named):
    operation = Operation(contract="local", revision="1", name="provide")
    intent = Intent(scope="home", outcome=outcome, subject="requested", evidence=evidence,
                    source="first" if named else None)
    base = Declaration(scope="home", id="first", revision="1", provider="first", outcome=outcome,
                       subject="requested", evidence=evidence, operation=operation)
    declarations = [
        base.model_copy(update={"id": "wrong-subject", "subject": "other"}),
        base.model_copy(update={"id": "wrong-evidence", "evidence": "insufficient"}),
        base.model_copy(update={"id": "unauthorized"}),
        base,
        base.model_copy(update={"id": "second", "provider": "second"}),
    ]
    calls = []

    async def handle(item):
        calls.append(item.id)
        return Result(Status.UNAVAILABLE if item.id == "first" else Status.FULFILLED, item.id)

    result = await fulfill(intent, declarations, {operation: handle}, permitted=lambda d: d.id != "unauthorized")
    assert calls == (["first"] if named else ["first", "second"])
    assert result.status == (Status.UNAVAILABLE if named else Status.FULFILLED)


@pytest.mark.asyncio
async def test_unknown_is_not_retried_on_another_provider():
    base = Declaration(scope="home", id="first", provider="first", revision="1", outcome="play", subject="movie",
                       evidence="rendered", operation=Operation(contract="local", revision="1", name="play"))
    intent = Intent(scope="home", outcome="play", subject="movie", evidence="rendered")

    async def handle(item):
        assert item.id == "first"
        return Result(Status.UNKNOWN, "Playback may have started")

    result = await fulfill(intent, [base, base.model_copy(update={"id": "second"})], {base.operation: handle},
                           permitted=lambda item: True)
    assert result.status == Status.UNKNOWN


@pytest.mark.asyncio
async def test_terminal_uses_registered_source_and_personal_precedence(monkeypatch):
    operation = Operation(contract="ozma.voice-local", revision="1", name="jellyfin.play")
    movie = Intent(scope="home", outcome="play-movie", subject="Serenity", evidence="advancing-video")
    other = movie.model_copy(update={"subject": "Dune"})
    offers = [Declaration(scope="home", id=subject, provider="jellyfin", revision="1", outcome=movie.outcome,
                          subject=subject, evidence=movie.evidence, operation=operation)
              for subject in (movie.subject, other.subject)]

    async def transcribe(*args, **kwargs):
        return "play my film"

    async def play(title, **kwargs):
        return Result(Status.FULFILLED, title)

    monkeypatch.setattr(voice_terminal, "transcribe", transcribe)
    monkeypatch.setattr(voice_terminal, "play_movie_result", play)
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030",
        jellyfin={"origin": "http://127.0.0.1:8096", "display_socket": "/tmp/movie.sock"},
        intents={"preferred": {"intent": movie, "phrases": ["play Serenity"]},
                 "corrected": {"intent": other, "phrases": ["play Dune", "play my film"]}},
        personal_phrases={"play my film": "preferred"}, correction_phrases={"play my film": "corrected"},
        fulfillment=offers,
    )
    assert await voice_terminal.run_turn(config, b"", "", None, jellyfin_token="test") == "Serenity"


@pytest.mark.asyncio
async def test_delayed_playback_does_not_replace_an_active_player(tmp_path):
    import asyncio
    import json

    calls = []

    async def player(reader, writer):
        request = json.loads(await reader.readline())
        calls.append(request["command"])
        writer.write(json.dumps({"request_id": request["request_id"], "error": "success", "data": False}).encode() + b"\n")
        await writer.drain()
        await reader.read()
        writer.close()

    ipc = tmp_path / "mpv.sock"
    async with await asyncio.start_unix_server(player, ipc):
        with pytest.raises(voice_display.DisplayOccupied):
            await voice_display.play(ipc, "http://127.0.0.1/movie", replace=False)
    assert calls == [["get_property", "idle-active"]]


@pytest.mark.asyncio
@pytest.mark.parametrize("outcome,evidence", [
    ("show-live-camera", "advancing-live-route"), ("play-movie", "advancing-video"),
    ("observe-power", "fixture-watts"),
])
async def test_planner_selection_swaps_without_changing_the_intent_or_handler(outcome, evidence):
    operation = Operation(contract="local", revision="1", name="provide")
    intent = Intent(scope="home", outcome=outcome, subject="requested", evidence=evidence)
    candidates = [Declaration(scope="home", outcome=outcome, subject="requested", evidence=evidence,
                              revision="1", provider=provider, id=provider, operation=operation)
                  for provider in ("z", "a")]

    async def handle(declaration):
        return Result(Status.FULFILLED, declaration.id)

    first = Operation(contract="planner", revision="1", name="declaration")
    second = Operation(contract="planner", revision="1", name="provider")
    for selected, expected in ((first, "z"), (second, "a")):
        result = await fulfill(
            intent, candidates, {operation: handle}, permitted=lambda _: True,
            planners=[PlannerOffer(scope="home", id="selected", operation=selected, outcomes=(outcome,))],
            planner_handlers={first: declared_order, second: provider_order},
            planner_permitted=lambda offer, candidate: True,
        )
        assert result == Result(Status.FULFILLED, expected)


@pytest.mark.asyncio
async def test_planner_cannot_widen_projection_or_reuse_stale_proposal():
    operation = Operation(contract="local", revision="1", name="play")
    intent = Intent(scope="home", outcome="movie", subject="requested", evidence="rendered")
    base = Declaration(scope="home", id="valid", provider="a", revision="1", outcome="movie",
                       subject="requested", evidence="rendered", operation=operation)
    candidates = [base, base.model_copy(update={"id": "withheld"}), base.model_copy(update={"id": "wrong", "subject": "other"})]
    seen = []

    async def propose(request):
        seen.append(request.occurrence)
        assert [candidate.id for candidate in request.candidates] == ["valid"]
        return Proposal(request.occurrence, (("withheld", "1"),))

    async def stale(request):
        seen.append(request.occurrence)
        return Proposal(request.occurrence, (("valid", "1"),), valid_for=-1)

    async def handle(item):
        assert item.id == "valid"
        return Result(Status.FULFILLED, item.id)

    callbacks = {}
    offers = []
    for callback in (propose, stale, declared_order):
        planner_operation = Operation(contract="planner", revision="1", name=callback.__name__)
        callbacks[planner_operation] = callback
        offers.append(PlannerOffer(scope="home", id=callback.__name__, operation=planner_operation, outcomes=("movie",)))
    result = await fulfill(intent, candidates, {operation: handle}, permitted=lambda _: True, planners=offers,
                           planner_handlers=callbacks, planner_permitted=lambda offer, item: item.id != "withheld")
    assert len(seen) == 2 and seen[0] == seen[1]
    assert result == Result(Status.FULFILLED, "valid")


@pytest.mark.asyncio
async def test_registered_fixture_power_requires_fresh_numeric_watts(monkeypatch):
    from datetime import datetime, timezone

    payload = {
        "state": "0.008", "attributes": {"device_class": "power", "unit_of_measurement": "kW"},
        "last_updated": datetime.now(timezone.utc).isoformat(),
    }

    async def read(client, origin, entity):
        assert entity == "sensor.front_light_power"
        return payload

    monkeypatch.setattr(voice_home_assistant, "_read_entity", read)
    intent = Intent(scope="home", outcome="observe-power", subject="front-light", evidence="fixture-watts")
    operation = Operation(contract="ozma.voice-local", revision="1", name="home-assistant.state")
    declaration = Declaration(scope=intent.scope, outcome=intent.outcome, subject=intent.subject, evidence=intent.evidence,
                              id="front", provider="home-assistant", revision="1", operation=operation)
    config = voice_terminal.VoiceConfig(
        nemo_origin="http://127.0.0.1:18030", home_assistant_origin="http://127.0.0.1:8123",
        bindings={"front": {"phrases": ["front light power"], "operation": "read_state",
                            "entity_id": "sensor.front_light_power"}},
        fulfillment=[declaration],
    )
    assert (await voice_terminal.run_registered(config, intent, "test", "")).message == (
        "The configured fixture sensor reports 8 watts."
    )
    payload["attributes"]["unit_of_measurement"] = "kWh"
    assert (await voice_terminal.run_registered(config, intent, "test", "")).status == Status.UNAVAILABLE


@pytest.mark.asyncio
async def test_http_planner_receives_only_its_projection(monkeypatch):
    import json

    operation = Operation(contract="local", revision="1", name="play")
    planner_op = Operation(contract="ozma.planner-http", revision="1", name="media")
    intent = Intent(scope="home", outcome="movie", subject="requested", evidence="rendered")
    base = Declaration(scope="home", id="valid", provider="a", revision="1", outcome="movie",
                       subject="requested", evidence="rendered", operation=operation)
    client = httpx.AsyncClient

    def endpoint(request):
        payload = json.loads(request.content)
        assert [candidate["id"] for candidate in payload["candidates"]] == ["valid"]
        assert payload["intent"]["subject"] == "requested"
        return httpx.Response(200, json={"occurrence": payload["occurrence"], "bindings": [["valid", "1"]], "valid_for": 2})

    async def invoke(declaration):
        return Result(Status.FULFILLED, declaration.id)

    monkeypatch.setattr(httpx, "AsyncClient", lambda **kwargs: client(transport=httpx.MockTransport(endpoint), **kwargs))
    result = await fulfill(
        intent, [base, base.model_copy(update={"id": "private", "provider": "b"})],
        {operation: invoke}, permitted=lambda _: True,
        planners=[PlannerOffer(scope="home", id="http", operation=planner_op, outcomes=("movie",))],
        planner_handlers={planner_op: bind_http_planner("http://127.0.0.1:9998/plan")},
        planner_permitted=lambda offer, candidate: candidate.provider == "a",
    )
    assert result == Result(Status.FULFILLED, "valid")
