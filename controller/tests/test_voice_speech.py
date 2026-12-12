import asyncio
import io
import json
import wave

import pytest
from aiohttp import web

from controller import voice_speech


@pytest.mark.asyncio
async def test_transcribe_multipart_and_response_limit(monkeypatch):
    audio_buffer = io.BytesIO()
    with wave.open(audio_buffer, "wb") as wav:
        wav.setparams((1, 2, 16_000, 0, "NONE", "not compressed"))
        wav.writeframes(b"\x00\x01" * 160)
    audio = audio_buffer.getvalue()

    async def transcriptions(request):
        fields = await request.post()
        assert fields["model"] == "nemotron-3.5"
        assert fields["language"] == "en"
        assert fields["file"].content_type == "audio/wav"
        assert fields["file"].file.read() == audio
        return web.json_response({"text": " hello "})

    app = web.Application()
    app.router.add_post("/v1/audio/transcriptions", transcriptions)
    runner = web.AppRunner(app)
    await runner.setup()
    try:
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        _, port = runner.addresses[0]
        origin = f"http://127.0.0.1:{port}/"
        assert await voice_speech.transcribe(audio, origin=origin) == "hello"

        monkeypatch.setattr(voice_speech, "_MAX_TRANSCRIPT_BYTES", 8)
        with pytest.raises(voice_speech.SpeechError, match="transcript limit"):
            await voice_speech.transcribe(audio, origin=origin)
    finally:
        await runner.cleanup()


@pytest.mark.asyncio
@pytest.mark.parametrize("finish", [b'{"type":"audio-stop"}\n', b"", b"oversized"])
async def test_synthesize_wyoming_framing(finish):
    audio_format = {"rate": 22_050, "width": 2, "channels": 1}
    pcm = b"\x00\x01\x02\x03"

    async def piper(reader, writer):
        try:
            request = json.loads(await reader.readline())
            assert request == {
                "type": "synthesize",
                "data": {"text": "hello", "voice": {"name": "test-voice"}},
            }
            data = json.dumps(audio_format).encode()
            writer.write(json.dumps({"type": "audio-start", "data_length": len(data)}).encode())
            writer.write(b"\n" + data)
            chunk = {"type": "audio-chunk", "data": audio_format, "payload_length": len(pcm)}
            writer.write(json.dumps(chunk).encode() + b"\n" + pcm)
            if finish == b"oversized":
                writer.write(b'{"type":"audio-chunk","payload_length":99999999}\n')
            else:
                writer.write(finish)
            await writer.drain()
        finally:
            writer.close()
            await writer.wait_closed()

    server = await asyncio.start_server(piper, "127.0.0.1", 0)
    async with server:
        host, port = server.sockets[0].getsockname()
        result = voice_speech.synthesize("hello", host=host, port=port, voice="test-voice")
        if finish == b"oversized":
            with pytest.raises(voice_speech.SpeechError, match="payload length"):
                await result
        elif not finish:
            with pytest.raises(voice_speech.SpeechError, match="before audio-stop"):
                await result
        else:
            with wave.open(io.BytesIO(await result)) as wav:
                assert (wav.getframerate(), wav.getsampwidth(), wav.getnchannels()) == (22_050, 2, 1)
                assert wav.readframes(wav.getnframes()) == pcm
