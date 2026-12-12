"""Local NeMo ASR and Wyoming Piper TTS for the controller voice path."""

import asyncio
import io
import json
import wave

import aiohttp

MAX_WAV_BYTES = 8 * 1024 * 1024
MAX_TEXT_CHARS = 1200
_MAX_TRANSCRIPT_BYTES = 64 * 1024
_MAX_EVENT_METADATA_BYTES = 16 * 1024
_MAX_EVENT_PAYLOAD_BYTES = 128 * 1024
_MAX_EVENTS = 16_384
_MAX_PCM_BYTES = 16 * 1024 * 1024
_ASR_TIMEOUT = 20
_TTS_TIMEOUT = 30


class SpeechError(RuntimeError):
    """A speech request could not be served."""


async def transcribe(
    audio: bytes, *, origin: str, model: str = "nemotron-3.5", language: str = "en"
) -> str:
    """Transcribe a PCM WAV; an empty transcript indicates no recognized speech."""
    if not audio or len(audio) > MAX_WAV_BYTES:
        raise SpeechError("NeMo WAV is empty or exceeds the upload limit")
    if not 1 <= len(model) <= 128 or not 1 <= len(language) <= 32:
        raise SpeechError("Invalid NeMo model or language")

    form = aiohttp.FormData()
    form.add_field("model", model)
    form.add_field("language", language)
    form.add_field("file", audio, filename="recording.wav", content_type="audio/wav")
    try:
        async with aiohttp.ClientSession(
            timeout=aiohttp.ClientTimeout(total=_ASR_TIMEOUT),
            auto_decompress=False,
            headers={"Accept-Encoding": "identity"},
        ) as session:
            async with session.post(
                f"{origin.rstrip('/')}/v1/audio/transcriptions", data=form, allow_redirects=False
            ) as response:
                if response.status != 200:
                    raise SpeechError(f"NeMo returned HTTP {response.status}")
                body = bytearray()
                async for chunk in response.content.iter_chunked(8192):
                    if len(body) + len(chunk) > _MAX_TRANSCRIPT_BYTES:
                        raise SpeechError("NeMo response exceeds the transcript limit")
                    body.extend(chunk)
                result = json.loads(body)
    except TimeoutError:
        raise SpeechError("NeMo transcription timed out") from None
    except aiohttp.ClientError:
        raise SpeechError("NeMo request failed") from None
    except (ValueError, RecursionError):
        raise SpeechError("NeMo returned an invalid transcription response") from None

    if not isinstance(result, dict) or not isinstance(result.get("text"), str):
        raise SpeechError("NeMo response is missing transcript text")
    return result["text"].strip()


async def _read_wyoming_event(reader: asyncio.StreamReader) -> tuple[str, dict, bytes]:
    # A Wyoming event is a newline-terminated JSON header followed by optional
    # length-prefixed JSON data and binary payload, in that order.
    header = json.loads(await reader.readuntil(b"\n"))
    if not isinstance(header, dict) or not isinstance(header.get("type"), str):
        raise SpeechError("Piper returned an invalid event header")

    data_length = header.get("data_length", 0)
    payload_length = header.get("payload_length", 0)
    if type(data_length) is not int or not 0 <= data_length <= _MAX_EVENT_METADATA_BYTES:
        raise SpeechError("Piper returned an invalid event data length")
    if type(payload_length) is not int or not 0 <= payload_length <= _MAX_EVENT_PAYLOAD_BYTES:
        raise SpeechError("Piper returned an invalid event payload length")
    if payload_length and header["type"] != "audio-chunk":
        raise SpeechError("Piper sent an unexpected event payload")

    data = header.get("data", {})
    extra_data = json.loads(await reader.readexactly(data_length)) if data_length else {}
    if not isinstance(data, dict) or not isinstance(extra_data, dict):
        raise SpeechError("Piper returned invalid event data")
    payload = await reader.readexactly(payload_length)
    return header["type"], {**data, **extra_data}, payload


async def synthesize(
    text: str, *, host: str, port: int = 10200, voice: str | None = None
) -> bytes:
    """Synthesize text with Piper and wrap the returned PCM in a WAV."""
    text = text.strip()
    if not text or len(text) > MAX_TEXT_CHARS:
        raise SpeechError("Piper text is empty or exceeds the synthesis limit")
    data = {"text": text}
    if voice is not None:
        if not voice or len(voice) > 128:
            raise SpeechError("Invalid Piper voice name")
        data["voice"] = {"name": voice}
    request = json.dumps({"type": "synthesize", "data": data}).encode("ascii") + b"\n"

    pcm = bytearray()
    audio_format = None
    try:
        async with asyncio.timeout(_TTS_TIMEOUT):
            reader, writer = await asyncio.open_connection(host, port, limit=_MAX_EVENT_METADATA_BYTES)
            try:
                writer.write(request)
                await writer.drain()
                for _ in range(_MAX_EVENTS):
                    event_type, event_data, payload = await _read_wyoming_event(reader)
                    if event_type == "error":
                        raise SpeechError("Piper returned a synthesis error")
                    if event_type == "audio-start":
                        rate = event_data.get("rate")
                        width = event_data.get("width")
                        channels = event_data.get("channels")
                        if (
                            audio_format is not None
                            or type(rate) is not int
                            or not 1 <= rate <= 192_000
                            or type(width) is not int
                            or not 1 <= width <= 4
                            or type(channels) is not int
                            or not 1 <= channels <= 8
                        ):
                            raise SpeechError("Piper returned an invalid audio format")
                        audio_format = (rate, width, channels)
                    elif event_type == "audio-chunk":
                        if audio_format is None:
                            raise SpeechError("Piper sent an audio chunk before audio-start")
                        chunk_format = tuple(event_data.get(key) for key in ("rate", "width", "channels"))
                        if chunk_format != audio_format:
                            raise SpeechError("Piper changed the audio format during synthesis")
                        if len(pcm) + len(payload) > _MAX_PCM_BYTES:
                            raise SpeechError("Piper audio exceeds the output limit")
                        pcm.extend(payload)
                    elif event_type == "audio-stop":
                        break
                else:
                    raise SpeechError("Piper exceeded the event limit")
            finally:
                writer.close()
    except TimeoutError:
        raise SpeechError("Piper synthesis timed out") from None
    except asyncio.IncompleteReadError:
        raise SpeechError("Piper closed the connection before audio-stop") from None
    except OSError:
        raise SpeechError("Piper connection failed") from None
    except (ValueError, RecursionError, asyncio.LimitOverrunError):
        raise SpeechError("Piper returned a malformed event") from None

    if audio_format is None or not pcm:
        raise SpeechError("Piper returned no audio")
    rate, width, channels = audio_format
    if len(pcm) % (width * channels):
        raise SpeechError("Piper returned incomplete PCM frames")
    out = io.BytesIO()
    with wave.open(out, "wb") as wav:
        wav.setparams((channels, width, rate, 0, "NONE", "not compressed"))
        wav.writeframes(pcm)
    return out.getvalue()
