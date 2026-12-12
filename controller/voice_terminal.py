"""Local push-to-talk voice client for Home Assistant and Jellyfin."""

from __future__ import annotations

import argparse
import asyncio
import io
import json
import os
from pathlib import Path
import select
import signal
import sqlite3
import subprocess
import sys
import tempfile
from time import time
import wave
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from pydantic import BaseModel, ConfigDict, Field, model_validator

from .intent_fulfillment import (
    Declaration, Intent, IntentPhrase, Operation, PlannerOffer, Result, Status,
    bind_http_planner, declared_order, fulfill, provider_order,
)
from .media_router import MediaRouter, MediaRouterConfig
from .voice_catalog import Catalog, Receiver, play_catalog_movie
from .voice_live import LiveConfig
from .voice_sequences import SequenceConfig
from .voice_display import DisplayError
from .voice_frigate import FrigateError, last_person, show_camera
from .voice_home_assistant import HomeAssistantError, execute, read_power
from .voice_intent import IntentError, resolve
from .voice_jellyfin import movie_available, movie_title, play_movie, play_movie_result
from .voice_media import VideoVariant
from .voice_pending import PendingMovie, PendingMovies
from .voice_preferences import correction_store
from .voice_seerr import Seerr, SeerrError, download_status
from .voice_speech import SpeechError, synthesize, transcribe
from .workflow_effects import Interaction, Node, Update, UpdateJournal, Watch, run_effect_graph


MAX_SECONDS = 12
SAMPLE_RATE = 16_000
MAX_WAV_BYTES = MAX_SECONDS * SAMPLE_RATE * 2 + 4096


class Binding(BaseModel):
    model_config = ConfigDict(extra="forbid")

    phrases: list[str] = Field(min_length=1)
    operation: str
    entity_id: str
    verify_entity_id: str | None = None
    verify_state: str | None = None


class JellyfinConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    origin: str
    display_socket: Path
    user_id: str = ""


class SeerrConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    origin: str
    user_id: int = Field(ge=1)
    poll_seconds: float = Field(default=30, ge=1, le=3600)
    watch_seconds: float = Field(default=86400, ge=1, le=604800)
    autoplay_seconds: float = Field(default=1800, ge=1, le=86400)
    autoplay_requested_movies: bool = False
    watch_external_requests: bool = False
    radarr_origin: str | None = None


class FrigateQuery(BaseModel):
    model_config = ConfigDict(extra="forbid")

    phrases: list[str] = Field(min_length=1)
    camera: str = Field(pattern=r"^[a-zA-Z0-9_-]+$")
    location: str
    zone: str | None = Field(default=None, pattern=r"^[a-zA-Z0-9_-]+$")


class FrigateStream(BaseModel):
    model_config = ConfigDict(extra="forbid")

    codec: str = Field(pattern=r"^[a-z0-9_]+$")
    width: int = Field(gt=0)
    height: int = Field(gt=0)
    bitrate: int = Field(default=0, ge=0)


class DirectCamera(BaseModel):
    model_config = ConfigDict(extra="forbid")

    origin: str
    stream: str = Field(pattern=r"^[a-zA-Z0-9_-]+$")
    name: str
    display_socket: Path
    metadata: FrigateStream


class FrigateView(BaseModel):
    model_config = ConfigDict(extra="forbid")

    phrases: list[str] = Field(min_length=1)
    name: str
    binding_id: str | None = None
    camera: str | None = Field(default=None, pattern=r"^[a-zA-Z0-9_-]+$")
    stream: str | None = Field(default=None, pattern=r"^[a-zA-Z0-9_-]+$")
    stream_metadata: dict[str, FrigateStream] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_source(self) -> FrigateView:
        if bool(self.camera) == bool(self.stream):
            raise ValueError("Configure a camera for automatic selection or an explicit stream override.")
        return self


class FrigateConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    origin: str
    timezone: str
    queries: list[FrigateQuery] = Field(default_factory=list)
    views: list[FrigateView] = Field(default_factory=list)
    restream_origin: str = "rtsp://127.0.0.1:8554"
    display_socket: Path | None = None
    probe_missing_metadata: bool = True


class VoiceConfig(BaseModel):
    model_config = ConfigDict(extra="forbid")

    home_assistant_origin: str | None = None
    nemo_origin: str
    nemo_model: str = "nemotron-3.5"
    piper_host: str = "127.0.0.1"
    piper_port: int = Field(default=10200, ge=1, le=65535)
    piper_voice: str | None = None
    language: str = "en"
    inference_origin: str | None = None
    inference_model: str | None = None
    microphone: str = "default"
    speaker: str = "default"
    bindings: dict[str, Binding] = Field(default_factory=dict)
    jellyfin: JellyfinConfig | None = None
    seerr: SeerrConfig | None = None
    live_media: LiveConfig | None = None
    sequences: SequenceConfig | None = None
    frigate: FrigateConfig | None = None
    video_height: int = Field(default=720, ge=144, le=4320)
    video_codec: str | None = Field(default=None, pattern=r"^[a-z0-9_]+$")
    video_max_bitrate: int | None = Field(default=None, gt=0)
    fulfillment: list[Declaration] = Field(default_factory=list)
    intents: dict[str, IntentPhrase] = Field(default_factory=dict)
    personal_phrases: dict[str, str] = Field(default_factory=dict)
    correction_phrases: dict[str, str] = Field(default_factory=dict)
    direct_cameras: dict[str, DirectCamera] = Field(default_factory=dict)
    planners: list[PlannerOffer] | None = None
    planner_endpoints: dict[str, str] = Field(default_factory=dict)
    planner_providers: dict[str, set[str]] = Field(default_factory=dict)
    workflow_journal: Path | None = None
    pending_movies: Path | None = None
    catalogs: list[Catalog] = Field(default_factory=list)
    catalog_receivers: dict[str, Receiver] = Field(default_factory=dict)
    correction_store_path: Path | None = None

    @model_validator(mode="after")
    def unique_fulfillment_ids(self) -> VoiceConfig:
        if len({(item.scope, item.id) for item in self.fulfillment}) != len(self.fulfillment):
            raise ValueError("Fulfillment IDs must be unique within their scope.")
        if (set(self.personal_phrases.values()) | set(self.correction_phrases.values())) - self.intents.keys():
            raise ValueError("Personal phrases must refer to configured intents.")
        remote = [item for item in self.planners or () if item.operation.contract == "ozma.planner-http"]
        if {item.id for item in remote} != self.planner_endpoints.keys():
            raise ValueError("Each HTTP planner needs an explicitly authorized endpoint binding.")
        if {item.id for item in remote} != self.planner_providers.keys():
            raise ValueError("Each HTTP planner needs an explicit provider disclosure allowlist.")
        if len({item.operation for item in remote}) != len(remote) or len({item.id for item in remote}) != len(remote):
            raise ValueError("HTTP planner operations and endpoint IDs must each be unique.")
        for item in remote:
            if item.operation.revision != "1":
                raise ValueError("The HTTP planner binding only supports revision 1.")
            bind_http_planner(self.planner_endpoints[item.id])
        return self


def read_utterance(path: Path) -> bytes:
    with path.open("rb") as source:
        audio = source.read(MAX_WAV_BYTES + 1)
    if len(audio) > MAX_WAV_BYTES:
        raise ValueError("The utterance exceeds the recording limit.")
    with wave.open(io.BytesIO(audio), "rb") as recording:
        if (recording.getnchannels(), recording.getsampwidth(), recording.getframerate()) != (
            1, 2, SAMPLE_RATE
        ):
            raise ValueError("Use 16 kHz mono, 16-bit PCM WAV audio.")
        frames = recording.getnframes()
        if not 0 < frames <= MAX_SECONDS * SAMPLE_RATE:
            raise ValueError("The recording is empty or too long.")
        if len(recording.readframes(frames)) != 2 * frames:
            raise ValueError("The WAV recording is incomplete.")
    return audio


def capture(microphone: str) -> bytes:
    if not sys.stdin.isatty():
        raise ValueError("Microphone capture requires a terminal. Use --wav for recorded audio.")
    input("Press Enter to start recording. ")
    with tempfile.TemporaryDirectory(prefix="ozma-voice-") as directory:
        recording = Path(directory) / "utterance.wav"
        with subprocess.Popen(
            ["arecord", "-q", "-D", microphone, "-t", "wav", "-f", "S16_LE",
             "-c", "1", "-r", str(SAMPLE_RATE), "-d", str(MAX_SECONDS), str(recording)]
        ) as process:
            try:
                print(f"Recording. Press Enter to stop (maximum {MAX_SECONDS} seconds).", flush=True)
                readable, _, _ = select.select([sys.stdin], [], [], MAX_SECONDS)
                if readable:
                    sys.stdin.readline()
                    if process.poll() is None:
                        process.send_signal(signal.SIGINT)
                process.wait(timeout=3)
            finally:
                if process.poll() is None:
                    process.kill()
        if process.returncode not in (0, 1, -signal.SIGINT) or not recording.exists():
            raise ValueError("Could not record from the configured microphone.")
        return read_utterance(recording)


async def run_turn(
    config: VoiceConfig, audio: bytes, token: str, inference_key: str | None, *, jellyfin_token: str = "",
    interaction: Interaction | None = None,
) -> str:
    try:
        text = await transcribe(
            audio, origin=config.nemo_origin, model=config.nemo_model, language=config.language
        )
    except SpeechError:
        return "I couldn't transcribe that. No action was sent."
    if not text.strip():
        return "I didn't hear a command. No action was sent."
    registered = {f"intent:{key}": binding.phrases for key, binding in config.intents.items()}
    for phrases in (config.personal_phrases, config.correction_phrases):
        # This local terminal configuration is the operator's scope. Do not
        # infer a speaker profile on a shared microphone.
        if not phrases:
            continue
        try:
            preferred = await resolve(text, {key: [phrase for phrase, target in phrases.items() if target == key]
                                              for key in set(phrases.values())})
        except IntentError:
            return "That phrase has conflicting saved interpretations. Please be more specific."
        if preferred:
            return (await run_registered(config, config.intents[preferred].intent, token, jellyfin_token)).message
    try:
        explicit = await resolve(text, registered) if registered else None
    except IntentError:
        return "That matches more than one configured intent. Please be more specific."
    if explicit:
        return (await run_registered(config, config.intents[explicit.removeprefix("intent:")].intent, token, jellyfin_token)).message
    if getattr(config, "live_media", None):
        from .voice_live import handle_live
        reply = await handle_live(text, config, jellyfin_token)
        if reply is not None:
            return reply
    if getattr(config, "sequences", None):
        from .voice_sequences import handle_sequence
        reply = await handle_sequence(text, config, jellyfin_token)
        if reply is not None:
            return reply
    media_text = text.strip().rstrip(".!?")
    autoplay = media_text.casefold().endswith(" when available")
    if autoplay:
        media_text = media_text[:-len(" when available")]
    from .voice_catalog import parse_movie_request
    providers = {catalog.provider for catalog in config.catalogs} | {"jellyfin"}
    destinations = {dest for catalog in config.catalogs for dest in catalog.destinations}
    parsed = parse_movie_request(media_text, providers, destinations)
    if (config.jellyfin or config.catalogs) and parsed:
        title, named_source, destination = parsed
        intent = Intent(scope="home", outcome="play-movie", subject=title, evidence="advancing-video",
                        source=named_source, destination=destination)
        result = await run_registered(config, intent, token, jellyfin_token, inference_key=inference_key)
        try:
            if (result.status == Status.NOT_FOUND and config.jellyfin and config.seerr and interaction
                    and not named_source and destination == "virtual-display"):
                return await request_movie(
                    config, title, jellyfin_token,
                    autoplay or config.seerr.autoplay_requested_movies, interaction,
                )
            return result.message
        except (DisplayError, SeerrError) as exc:
            return str(exc)
    frigate_queries = config.frigate.queries if config.frigate else []
    frigate_views = config.frigate.views if config.frigate else []
    candidates = {
        **{f"home_assistant:{key}": binding.phrases for key, binding in config.bindings.items()},
        **{f"frigate:{index}": query.phrases for index, query in enumerate(frigate_queries)},
        **{f"frigate_view:{index}": view.phrases for index, view in enumerate(frigate_views)},
        **registered,
    }
    try:
        binding_id = await resolve(
            text,
            candidates,
            inference_origin=config.inference_origin,
            inference_model=config.inference_model,
            inference_key=inference_key,
        )
    except IntentError:
        return "I couldn't resolve that request. Try a configured phrase."
    if binding_id is None:
        return "I didn't match a configured command. Which device or workflow did you mean?"
    provider, _, target = binding_id.partition(":")
    if provider == "intent":
        return (await run_registered(config, config.intents[target].intent, token, jellyfin_token)).message
    if provider == "frigate_view" and config.frigate:
        view = frigate_views[int(target)]
        if config.frigate.display_socket is None:
            return "There is no virtual display configured for this camera."
        try:
            return await show_camera(
                origin=config.frigate.restream_origin, stream=view.stream, name=view.name,
                socket=config.frigate.display_socket, camera=view.camera,
                frigate_origin=config.frigate.origin, token=os.environ.get("OZMA_FRIGATE_TOKEN", ""),
                preferred_height=config.video_height, codec=config.video_codec,
                max_bitrate=config.video_max_bitrate,
                declared={name: VideoVariant(name, **info.model_dump()) for name, info in view.stream_metadata.items()},
                allow_probe=config.frigate.probe_missing_metadata,
            )
        except (DisplayError, FrigateError) as exc:
            return str(exc)
    if provider == "frigate" and config.frigate:
        query = frigate_queries[int(target)]
        try:
            return await last_person(
                origin=config.frigate.origin, camera=query.camera, location=query.location,
                timezone=ZoneInfo(config.frigate.timezone), zone=query.zone,
                token=os.environ.get("OZMA_FRIGATE_TOKEN", ""),
            )
        except (FrigateError, ZoneInfoNotFoundError):
            return "I couldn't verify the last person detection in Frigate."
    binding = config.bindings[target]
    if not config.home_assistant_origin or not token:
        return "Home Assistant isn't configured for this voice client."
    try:
        return await execute(
            origin=config.home_assistant_origin,
            token=token,
            operation=binding.operation,
            entity_id=binding.entity_id,
            verify_entity_id=binding.verify_entity_id,
            verify_state=binding.verify_state,
        )
    except HomeAssistantError as exc:
        return str(exc)


async def run_registered(config: VoiceConfig, intent: Intent, ha_token: str, jellyfin_token: str,
                         *, inference_key: str | None = None) -> Result:
    """Bind the local deployment's explicit operation allowlist."""
    async def power(item: Declaration) -> Result:
        if (item.outcome, item.evidence) != ("observe-power", "fixture-watts"):
            return Result(Status.REJECTED, "This operation only supports fixture power measurements.")
        binding = config.bindings.get(item.id)
        if not binding or binding.operation != "read_state" or not config.home_assistant_origin or not ha_token:
            return Result(Status.UNAVAILABLE, "There is no configured power reading.")
        try:
            message = await read_power(config.home_assistant_origin, ha_token, binding.entity_id)
        except HomeAssistantError as exc:
            return Result(Status.UNAVAILABLE, str(exc))
        return Result(Status.FULFILLED, message)

    async def movie(item: Declaration) -> Result:
        if (item.outcome, item.evidence) != ("play-movie", "advancing-video"):
            return Result(Status.REJECTED, "This operation only supports movie playback evidence.")
        if item.provider.casefold() != "jellyfin" or item.destination not in (None, "virtual-display"):
            return Result(Status.REJECTED, "This Jellyfin binding cannot use the requested source or display.")
        if not config.jellyfin or not jellyfin_token:
            return Result(Status.UNAVAILABLE, "Jellyfin is not configured.")
        try:
            return await play_movie_result(
                item.subject, origin=config.jellyfin.origin, token=jellyfin_token, socket=config.jellyfin.display_socket,
                user_id=config.jellyfin.user_id, preferred_height=config.video_height, codec=config.video_codec,
                max_bitrate=config.video_max_bitrate,
                inference_origin=config.inference_origin, inference_model=config.inference_model, inference_key=inference_key,
            )
        except DisplayError as exc:
            return Result(Status.UNKNOWN, str(exc))

    async def live(item: Declaration) -> Result:
        if (item.outcome, item.evidence) != ("show-live-camera", "advancing-live-route"):
            return Result(Status.REJECTED, "This operation cannot establish the requested camera evidence.")
        frigate = config.frigate
        if not frigate or not frigate.display_socket:
            return Result(Status.UNAVAILABLE, "The camera display is not configured.")
        view = next((view for view in frigate.views if (view.binding_id or view.name) == item.id), None)
        if not view:
            return Result(Status.UNAVAILABLE, "The camera binding is not configured.")
        try:
            message = await show_camera(
                origin=frigate.restream_origin, name=view.name, socket=frigate.display_socket,
                camera=view.camera, stream=view.stream, frigate_origin=frigate.origin,
                token=os.environ.get("OZMA_FRIGATE_TOKEN", ""), preferred_height=config.video_height,
                codec=config.video_codec, max_bitrate=config.video_max_bitrate,
                declared={name: VideoVariant(name, **info.model_dump()) for name, info in view.stream_metadata.items()},
                allow_probe=frigate.probe_missing_metadata,
            )
        except FrigateError as exc:
            return Result(Status.UNAVAILABLE, str(exc))
        except DisplayError as exc:
            return Result(Status.UNKNOWN, str(exc))
        return Result(Status.FULFILLED, message)

    async def direct_camera(item: Declaration) -> Result:
        if (item.outcome, item.evidence) != ("show-live-camera", "advancing-live-route"):
            return Result(Status.REJECTED, "This operation cannot establish the requested camera evidence.")
        direct = config.direct_cameras.get(item.id)
        if not direct:
            return Result(Status.UNAVAILABLE, "The direct camera binding is not configured.")
        try:
            message = await show_camera(
                origin=direct.origin, stream=direct.stream, name=direct.name, socket=direct.display_socket,
                preferred_height=config.video_height, codec=config.video_codec, max_bitrate=config.video_max_bitrate,
                declared={direct.stream: VideoVariant(direct.stream, **direct.metadata.model_dump())}, allow_probe=False,
            )
        except FrigateError as exc:
            return Result(Status.UNAVAILABLE, str(exc))
        except DisplayError as exc:
            return Result(Status.UNKNOWN, str(exc))
        return Result(Status.FULFILLED, message)

    from .voice_catalog import find_catalog_routes, play_routes
    declarations = list(config.fulfillment)
    catalog_op = Operation(contract="ozma.voice-local", revision="1", name="catalog.play")
    jellyfin_op = Operation(contract="ozma.voice-local", revision="1", name="jellyfin.play")
    catalog_routes = []
    destination = intent.destination or "virtual-display"
    discovery = None
    if (intent.outcome, intent.evidence) == ("play-movie", "advancing-video"):
        explicit = [item for item in declarations if item.scope == intent.scope and item.outcome == intent.outcome
                    and item.subject.casefold() == intent.subject.casefold()]
        if explicit:
            declarations = [item.model_copy(update={"subject": intent.subject, "destination": item.destination or "virtual-display"})
                            for item in explicit]
        intent = intent.model_copy(update={"destination": destination})
        catalogs = [catalog for catalog in config.catalogs if (not explicit and intent.scope == "home") or any(
            item.operation == catalog_op and item.provider == catalog.provider and item.evidence == intent.evidence
            and (item.destination or "virtual-display") == destination for item in explicit)]
        if catalogs:
            discovery = await find_catalog_routes(intent.subject, catalogs, source=intent.source, destination=destination,
                                                  receiver=config.catalog_receivers.get(destination))
            if isinstance(discovery, Result):
                if discovery.status == Status.REJECTED:
                    return discovery
            else:
                catalog_routes = discovery
        available_catalogs = {route.catalog.provider for route in catalog_routes}
        declarations = [item for item in declarations if item.operation != catalog_op or item.provider in available_catalogs]
        if not explicit and intent.scope == "home":
            providers = [(provider, catalog_op) for provider in dict.fromkeys(r.catalog.provider for r in catalog_routes)]
            if config.jellyfin and destination == "virtual-display":
                providers.append(("jellyfin", jellyfin_op))
            declarations = [Declaration(scope=intent.scope, outcome=intent.outcome, evidence=intent.evidence,
                                        subject=intent.subject, destination=destination, provider=provider,
                                        operation=op, revision="1", id=f"{op.name}:{provider}") for provider, op in providers]

    async def catalog_movie(item: Declaration) -> Result:
        if (item.outcome, item.evidence) != ("play-movie", "advancing-video") or item.destination != destination:
            return Result(Status.REJECTED, "This catalogue binding cannot fulfill that request.")
        return await play_routes([r for r in catalog_routes if r.catalog.provider == item.provider], destination)

    handlers = {
        Operation(contract="ozma.voice-local", revision="1", name="home-assistant.state"): power,
        jellyfin_op: movie,
        catalog_op: catalog_movie,
        Operation(contract="ozma.voice-local", revision="1", name="frigate.view"): live,
        Operation(contract="ozma.voice-local", revision="1", name="camera.view"): direct_camera,
    }
    planner_handlers = {
        Operation(contract="ozma.planner-local", revision="1", name="declared-order"): declared_order,
        Operation(contract="ozma.planner-local", revision="1", name="provider-order"): provider_order,
    }
    for offer in config.planners or ():
        if offer.id in config.planner_endpoints and offer.operation.contract == "ozma.planner-http":
            planner_handlers[offer.operation] = bind_http_planner(config.planner_endpoints[offer.id])
    result = await fulfill(
        intent, declarations, handlers,
        permitted=lambda item: item in declarations,
        planners=config.planners, planner_handlers=planner_handlers,
        planner_permitted=lambda offer, item: offer.scope == item.scope and (
            offer.operation.contract != "ozma.planner-http" or item.provider in config.planner_providers[offer.id]
        ),
    )
    if result.status == Status.NOT_FOUND and isinstance(discovery, Result):
        return discovery
    return result


async def request_movie(
    config: VoiceConfig, title: str, jellyfin_token: str, autoplay: bool, interaction: Interaction
) -> str:
    seerr_config, jellyfin = config.seerr, config.jellyfin
    assert seerr_config is not None and jellyfin is not None
    seerr = Seerr(seerr_config.origin, os.environ.get("OZMA_SEERR_API_KEY", ""), seerr_config.user_id)
    movies = await seerr.find(title)
    if not movies:
        return "I couldn't find that title in Seerr either. Try its exact title and year."
    if len(movies) > 1:
        return "Seerr found more than one movie with that title. Try again with the release year."
    movie = movies[0]
    _, existing = await seerr.status(movie)
    if existing:
        prompt = f"Seerr already has {movie.label} or a request for it. Should I watch for it in Jellyfin?"
    else:
        prompt = f"{movie.label} isn't in Jellyfin. Do you want me to request a download through Seerr?"
    if autoplay:
        prompt += " I will play it on the virtual display once it's available."
    router = MediaRouter(MediaRouterConfig(
        jellyfin_url=jellyfin.origin.rstrip("/"), jellyfin_api_key=jellyfin_token,
        jellyfin_user_id=jellyfin.user_id,
    ))
    async def request() -> str:
        receipt = await seerr.request(movie)
        return receipt

    async def available() -> bool:
        if pending and (await pending.state(recorded_movie))[0] != 'watching':
            return True
        if not await movie_available(router, movie.title, movie.id):
            return False
        return await pending.claim(recorded_movie) if pending else True

    async def progress() -> tuple[str, str] | None:
        assert seerr_config.radarr_origin is not None
        return await download_status(seerr_config.radarr_origin, os.environ.get("OZMA_RADARR_API_KEY", ""), movie.id)

    async def play() -> str:
        if autoplay and asyncio.get_running_loop().time() > autoplay_until:
            return f"{movie.label} is ready, but the automatic playback window has ended. Ask me to play it when you're ready."
        return await play_movie(
            movie.label, origin=jellyfin.origin, token=jellyfin_token, socket=jellyfin.display_socket,
            user_id=jellyfin.user_id, tmdb_id=movie.id,
            preferred_height=config.video_height, codec=config.video_codec,
            max_bitrate=config.video_max_bitrate,
            replace=not autoplay,
        )

    autoplay_until = asyncio.get_running_loop().time() + seerr_config.autoplay_seconds
    pending = pending_for(config)
    clock = time()
    recorded_movie = PendingMovie(
        movie.id, movie.title, movie.year, clock + seerr_config.watch_seconds,
        clock + seerr_config.autoplay_seconds if autoplay else 0,
    )

    async def remember() -> str:
        assert pending is not None
        await pending.remember(recorded_movie)
        return "The movie watch is saved."

    async def create_request() -> str:
        if pending:
            await remember()
        return await request()

    async def deliver() -> str:
        assert pending is not None
        return await pending.deliver(recorded_movie, interaction, play)
    journal = UpdateJournal(config.workflow_journal) if config.workflow_journal else None

    async def record(update: Update) -> None:
        if journal:
            try:
                await journal.record(update)
            except (OSError, sqlite3.Error, ValueError):
                print("Could not record the workflow update.", file=sys.stderr)

    return await run_effect_graph(
        {
            "consent": Node("confirm", prompt, ("remember" if pending else "receipt") if existing else "request", "declined"),
            "remember": Node("invoke", "remember", "receipt"),
            "request": Node("invoke", "request", "receipt"),
            "receipt": Node("notify", "I'll watch for it in Jellyfin." if existing else "", "watch"),
            "watch": Node("wait", "available", "ready", "expired"),
            "ready": (
                Node("invoke", "deliver", "done") if pending else
                Node("notify", f"{movie.label} is now in Jellyfin.", "play")
                if autoplay else
                Node("confirm", f"{movie.label} is now in Jellyfin. Would you like to play it?", "play", "deferred")
            ),
            "play": Node("invoke", "play", "done"),
            "done": Node("finish", ""),
            "declined": Node("finish", "Okay. I didn't submit a request or start a watcher."),
            "deferred": Node("finish", "Okay. It's available in Jellyfin whenever you're ready."),
            "expired": Node("finish", f"I stopped watching. {movie.label} hasn't appeared in Jellyfin yet."),
        },
        "consent", interaction=interaction, actions={"request": create_request, "play": play, "remember": remember, "deliver": deliver},
        watches={"available": Watch(
            available, seerr_config.poll_seconds, seerr_config.watch_seconds,
            progress=progress if seerr_config.radarr_origin else None,
        )},
        on_update=record if journal else None,
    )


def pending_for(config: VoiceConfig) -> PendingMovies | None:
    if not config.pending_movies or not config.seerr or not config.jellyfin:
        return None
    return PendingMovies(config.pending_movies, json.dumps([
        config.seerr.origin, config.seerr.user_id, config.jellyfin.origin, config.jellyfin.user_id,
        str(config.jellyfin.display_socket),
    ]))


async def resume_movie_watches(config: VoiceConfig, token: str, interaction: Interaction) -> None:
    pending = pending_for(config)
    if not pending or not config.jellyfin or not config.seerr:
        raise ValueError("Configure pending_movies, Seerr and Jellyfin to resume movie watches.")
    jellyfin = config.jellyfin
    router = MediaRouter(MediaRouterConfig(
        jellyfin_url=jellyfin.origin.rstrip("/"), jellyfin_api_key=token, jellyfin_user_id=jellyfin.user_id,
    ))
    external = config.seerr.watch_external_requests
    seerr = Seerr(config.seerr.origin, os.environ.get("OZMA_SEERR_API_KEY", ""), config.seerr.user_id) if external else None
    while True:
        if seerr:
            cursor = await pending.cursor()
            try:
                if cursor is None:
                    await pending.cursor(await seerr.newest_request_id())
                else:
                    newest, requested = await seerr.requested_movies(cursor)
                    for request_id, movie, clock in requested:
                        if clock > time() or clock + config.seerr.watch_seconds <= time():
                            continue
                        await pending.remember(PendingMovie(
                            movie.id, movie.title, movie.year, clock + config.seerr.watch_seconds,
                            clock + config.seerr.autoplay_seconds if config.seerr.autoplay_requested_movies else 0,
                            occurrence=f'seerr-request:{request_id}', external=True,
                        ))
                    if newest != cursor:
                        await pending.cursor(newest)
            except SeerrError as exc:
                print(str(exc), file=sys.stderr)
        movies = await pending.watching(recover=True)
        if not movies and not external:
            return
        for movie in movies:
            if (await pending.state(movie))[0] == 'watching':
                if movie.expires <= time():
                    await pending.claim(movie)
                    continue
                if not await movie_available(router, movie.title, movie.id) or not await pending.claim(movie):
                    continue

            async def play() -> str:
                try:
                    return await play_movie(
                        movie.title, origin=jellyfin.origin, token=token, socket=jellyfin.display_socket,
                        user_id=jellyfin.user_id, tmdb_id=movie.id, replace=not movie.autoplay_until,
                        preferred_height=config.video_height, codec=config.video_codec, max_bitrate=config.video_max_bitrate,
                    )
                except DisplayError as exc:
                    return str(exc)
            await pending.deliver(movie, interaction, play)
        if external or await pending.watching(recover=True):
            await asyncio.sleep(config.seerr.poll_seconds)


class TerminalInteraction:
    def __init__(self, config: VoiceConfig, *, use_microphone: bool) -> None:
        self.config = config
        self.use_microphone = use_microphone

    async def notify(self, text: str) -> None:
        print(text, flush=True)
        try:
            await speak(self.config, text, None)
        except (SpeechError, OSError, subprocess.SubprocessError):
            pass

    async def confirm(self, prompt: str) -> bool:
        await self.notify(prompt)
        if self.use_microphone:
            try:
                answer = await transcribe(
                    capture(self.config.microphone), origin=self.config.nemo_origin,
                    model=self.config.nemo_model, language=self.config.language,
                )
            except (SpeechError, OSError, EOFError, ValueError, wave.Error, subprocess.TimeoutExpired):
                return False
        else:
            try:
                answer = input("Yes or no: ")
            except EOFError:
                return False
        return answer.strip().casefold().rstrip(".!?") == "yes"


async def speak(config: VoiceConfig, reply: str, destination: Path | None) -> None:
    audio = await synthesize(
        reply, host=config.piper_host, port=config.piper_port, voice=config.piper_voice
    )
    if destination is not None:
        with destination.open("xb") as output:
            output.write(audio)
    else:
        await asyncio.to_thread(
            subprocess.run, ["aplay", "-q", "-D", config.speaker], input=audio, check=True, timeout=30
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", required=True, type=Path)
    parser.add_argument("--wav", type=Path, help="Use recorded audio instead of the microphone")
    parser.add_argument("--reply-wav", type=Path, help="Save the reply instead of playing it")
    parser.add_argument("--resume-watches", action="store_true", help="Resume saved movie watches without recording an utterance")
    parser.add_argument("--profile", help="Explicit local operator profile for learning and applying corrections")
    parser.add_argument("--correct-to", metavar="INTENT", help="Record this utterance as evidence for a configured intent")
    correction_options = parser.add_mutually_exclusive_group()
    correction_options.add_argument("--list-corrections", action="store_true")
    correction_options.add_argument("--forget-correction", metavar="PHRASE")
    args = parser.parse_args()
    token = os.environ.get("OZMA_HA_TOKEN", "")
    jellyfin_token = os.environ.get("OZMA_JELLYFIN_API_KEY", "")
    if args.reply_wav and args.reply_wav.exists():
        parser.error("--reply-wav must name a new file.")
    try:
        config = VoiceConfig.model_validate_json(args.config.read_bytes())
        if not any((config.bindings, config.jellyfin, config.frigate, config.intents, config.catalogs, config.live_media)):
            parser.error("Configure Home Assistant, Jellyfin, or Frigate.")
        if config.bindings and (not config.home_assistant_origin or not token):
            parser.error("Set the Home Assistant origin and OZMA_HA_TOKEN for Home Assistant bindings.")
        if config.jellyfin and not jellyfin_token:
            parser.error("Set OZMA_JELLYFIN_API_KEY for Jellyfin playback.")
        if config.seerr and (not config.jellyfin or not os.environ.get("OZMA_SEERR_API_KEY")):
            parser.error("Seerr requires a Jellyfin configuration and OZMA_SEERR_API_KEY.")
        if args.resume_watches and (args.wav or args.reply_wav or not pending_for(config)):
            parser.error("Resume mode requires pending_movies and cannot be combined with WAV options.")
        if args.correct_to and (
            not args.profile or not config.correction_store_path or args.correct_to not in config.intents
            or args.resume_watches or args.list_corrections or args.forget_correction
        ):
            parser.error("Corrections require an explicit profile, a private correction store, and a configured intent key.")
        if args.list_corrections or args.forget_correction:
            if not args.profile or not config.correction_store_path or args.resume_watches:
                parser.error("Managing corrections requires an explicit profile and private correction store.")
            forget = " ".join(args.forget_correction.casefold().split()).rstrip(".!?… ") if args.forget_correction else None
            print(json.dumps(correction_store(config.correction_store_path, args.profile, forget=forget), ensure_ascii=False))
            return 0
        audio = None if args.resume_watches else read_utterance(args.wav) if args.wav else capture(config.microphone)
    except (OSError, EOFError, ValueError, sqlite3.Error, wave.Error, subprocess.TimeoutExpired) as exc:
        print(f"Could not start voice turn: {exc}", file=sys.stderr)
        return 1

    async def turn() -> int:
        if audio is None:
            try:
                await resume_movie_watches(config, jellyfin_token, TerminalInteraction(config, use_microphone=False))
            except (OSError, sqlite3.Error, ValueError) as exc:
                print(f"Could not resume movie watches: {exc}", file=sys.stderr)
                return 1
            return 0
        if args.profile and config.correction_store_path:
            try:
                phrase = None
                if args.correct_to:
                    phrase = await transcribe(audio, origin=config.nemo_origin, model=config.nemo_model, language=config.language)
                    if not phrase.strip():
                        raise ValueError("No phrase was recognized.")
                    phrase = " ".join(phrase.casefold().split()).rstrip(".!?… ")
                learned = await asyncio.to_thread(
                    correction_store, config.correction_store_path, args.profile, phrase=phrase, intent=args.correct_to,
                )
            except (SpeechError, OSError, sqlite3.Error, ValueError) as exc:
                print(f"Could not use the correction store: {exc}", file=sys.stderr)
                return 1
            if args.correct_to:
                print("Recorded as correction evidence. No provider action was sent.")
                return 0
            config.correction_phrases = {
                **{phrase: key for phrase, key in learned.items() if key in config.intents}, **config.correction_phrases,
            }
        interaction = TerminalInteraction(config, use_microphone=not args.wav) if sys.stdin.isatty() else None
        reply = await run_turn(
            config, audio, token, os.environ.get("OZMA_VOICE_INFERENCE_KEY"),
            jellyfin_token=jellyfin_token, interaction=interaction,
        )
        print(reply)
        try:
            await speak(config, reply, args.reply_wav)
        except (SpeechError, OSError, subprocess.SubprocessError):
            print("The spoken reply was unavailable. See the result above.", file=sys.stderr)
            return 1
        return 0

    return asyncio.run(turn())


if __name__ == "__main__":
    raise SystemExit(main())
