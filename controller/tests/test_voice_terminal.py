import asyncio

import pytest

from controller import voice_terminal


@pytest.mark.parametrize("inference_failure", [False, True])
def test_unresolved_command_cannot_dispatch(monkeypatch, inference_failure):
    async def transcribe(*args, **kwargs):
        return "turn on the street lights"

    async def execute(**kwargs):
        raise AssertionError(f"Unexpected dispatch: {kwargs['operation']}")

    monkeypatch.setattr(voice_terminal, "transcribe", transcribe)
    monkeypatch.setattr(voice_terminal, "execute", execute)
    if inference_failure:
        async def resolve(*args, **kwargs):
            raise voice_terminal.IntentError("Provider unavailable")

        monkeypatch.setattr(voice_terminal, "resolve", resolve)
    config = voice_terminal.VoiceConfig(
        home_assistant_origin="http://127.0.0.1:8123",
        nemo_origin="http://127.0.0.1:18030",
        bindings={
            "desk": voice_terminal.Binding(
                phrases=["Turn on the desk lamp"], operation="light.turn_on", entity_id="light.desk"
            )
        },
    )
    reply = asyncio.run(voice_terminal.run_turn(config, b"", "token", None))
    assert ("couldn't resolve" if inference_failure else "didn't match") in reply
