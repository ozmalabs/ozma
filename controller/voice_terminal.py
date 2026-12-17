"""Local push-to-talk voice client for Home Assistant and Jellyfin."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timezone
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
from .media_acquisition import AcquisitionRecord, AcquisitionState
from .media_acquisition_runtime import configured_runtime as acquisition_runtime
from .voice_catalog import Catalog, Receiver, find_catalog_routes, play_catalog_movie, play_routes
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
from .voice_seerr import Movie, Seerr, SeerrError, SeerrRequestRejected, download_status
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
    cancel_prefixes = (
        "cancel watching for ", "cancel the watch for ",
        "stop watching for ", "stop the watch for ",
    )
    folded_text = " ".join(text.casefold().split()).rstrip(".!?… ")
    for prefix in cancel_prefixes:
        if folded_text.startswith(prefix):
            title = folded_text[len(prefix):].strip()
            return await cancel_movie_watch_by_title(config, title)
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
    acquisition_binding = acquisition_runtime()
    request_target_names = (
        "OZMA_SEERR_REQUEST_SERVER_ID", "OZMA_SEERR_REQUEST_PROFILE_ID",
        "OZMA_SEERR_REQUEST_ROOT_FOLDER",
    )
    request_target_values = tuple(os.environ.get(name, "").strip() for name in request_target_names)
    request_target: dict[str, object] = {}
    if any(request_target_values):
        if not all(request_target_values):
            raise ValueError("Seerr request targeting requires server ID, profile ID, and root folder together.")
        try:
            server_id, profile_id = int(request_target_values[0]), int(request_target_values[1])
        except ValueError as exc:
            raise ValueError("Seerr request server and profile IDs must be integers.") from exc
        request_target = {
            "request_server_id": server_id,
            "request_profile_id": profile_id,
            "request_root_folder": request_target_values[2],
        }
    seerr = Seerr(
        seerr_config.origin, os.environ.get("OZMA_SEERR_API_KEY", ""),
        seerr_config.user_id, **request_target,
    )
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
        await mark_acquisition(AcquisitionState.imported, "Jellyfin reported the requested TMDB work available.")
        return await pending.claim(recorded_movie) if pending else True

    async def progress() -> tuple[str, str] | None:
        assert seerr_config.radarr_origin is not None
        observation = await download_status(
            seerr_config.radarr_origin, os.environ.get("OZMA_RADARR_API_KEY", ""), movie.id,
        )
        if observation is not None and (
            observation[0] in {"downloading", "queued"} or observation[0].startswith("eta:")
        ):
            await mark_acquisition(AcquisitionState.queued, observation[1])
        elif (
            observation is not None and observation[0] in {"not_found", "blocked"}
            and acquisition_binding is not None
        ):
            index, principal_scope = acquisition_binding
            records = await asyncio.to_thread(
                index.list_acquisitions, principal_scope, work_id=recorded_movie.work_id,
            )
            current = next(
                (record for record in records if record.acquisition_id == recorded_movie.occurrence), None,
            )
            if current is not None and current.state == AcquisitionState.queued:
                await mark_acquisition(AcquisitionState.unknown, observation[1])
        return observation

    async def play() -> str:
        if autoplay and asyncio.get_running_loop().time() > autoplay_until:
            return f"{movie.label} is ready, but the automatic playback window has ended. Ask me to play it when you're ready."
        result = await play_movie_result(
            movie.label, origin=jellyfin.origin, token=jellyfin_token, socket=jellyfin.display_socket,
            user_id=jellyfin.user_id, tmdb_id=movie.id,
            preferred_height=config.video_height, codec=config.video_codec,
            max_bitrate=config.video_max_bitrate,
            replace=not autoplay,
        )
        if result.status == Status.FULFILLED:
            await mark_acquisition(AcquisitionState.playable, "Receiver reported loaded video with advancing playback position.")
        return result.message

    autoplay_until = asyncio.get_running_loop().time() + seerr_config.autoplay_seconds
    pending = pending_for(config)
    clock = time()
    recorded_movie = PendingMovie(
        movie.id, movie.title, movie.year, clock + seerr_config.watch_seconds,
        clock + seerr_config.autoplay_seconds if autoplay else 0,
    )

    async def begin_acquisition() -> None:
        if acquisition_binding is None:
            return
        index, principal_scope = acquisition_binding
        now = datetime.now(timezone.utc)
        record = AcquisitionRecord(
            acquisition_id=recorded_movie.occurrence,
            idempotency_key=recorded_movie.occurrence,
            principal_scope=principal_scope,
            work_id=recorded_movie.work_id,
            provider="seerr",
            state=AcquisitionState.submitting,
            created_at=now,
            updated_at=now,
        )
        await asyncio.to_thread(index.begin_acquisition, record)

    async def mark_acquisition(
        state: AcquisitionState, evidence: str, provider_request_id: str | None = None,
    ) -> None:
        if acquisition_binding is None:
            return
        index, principal_scope = acquisition_binding
        await asyncio.to_thread(
            index.transition_acquisition,
            recorded_movie.occurrence, principal_scope, state,
            provider_request_id=provider_request_id,
            evidence=evidence[:1000],
        )

    async def remember() -> str:
        if pending:
            await pending.remember(recorded_movie)
        await begin_acquisition()
        if existing:
            await mark_acquisition(
                AcquisitionState.accepted,
                "Seerr already reported an active request or availability.",
                getattr(seerr, "last_request_id", None),
            )
        return "The movie watch is saved."

    async def create_request() -> str:
        if pending:
            await remember()
        else:
            await begin_acquisition()
        try:
            receipt = await request()
            request_id = getattr(seerr, "last_request_id", None)
            if not isinstance(request_id, str):
                request_id = None
            await mark_acquisition(
                AcquisitionState.accepted,
                "Seerr request accepted or confirmed by status readback.",
                request_id,
            )
            return receipt
        except SeerrRequestRejected as exc:
            if pending:
                await pending.transition(recorded_movie, "watching", "rejected", str(exc))
            await mark_acquisition(AcquisitionState.rejected, "Seerr explicitly rejected the request.")
            raise
        except SeerrError:
            await mark_acquisition(AcquisitionState.unknown, "Seerr request outcome could not be confirmed; automatic retry is disabled.")
            raise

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
            "consent": Node("confirm", prompt, "remember" if existing else "request", "declined"),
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


async def list_movie_watches(config: VoiceConfig) -> list[dict[str, str | bool]]:
    pending = pending_for(config)
    if pending is None:
        raise ValueError("Configure pending_movies, Seerr, and Jellyfin to manage movie watches.")
    watches = []
    for movie in await pending.watching(recover=True):
        state = await pending.state(movie)
        status = state[0] if state else "unknown"
        watches.append({
            "watch_id": movie.occurrence,
            "work_id": movie.work_id,
            "title": movie.title,
            "year": movie.year,
            "status": status,
            "cancellable": status in {"watching", "ready", "decision", "approved"},
        })
    return watches


async def cancel_movie_watch(config: VoiceConfig, watch_id: str) -> tuple[bool, str]:
    pending = pending_for(config)
    if pending is None:
        raise ValueError("Configure pending_movies, Seerr, and Jellyfin to manage movie watches.")
    if not watch_id.strip():
        raise ValueError("A watch ID from --list-watches is required.")
    for movie in await pending.watching(recover=True):
        if movie.occurrence != watch_id:
            continue
        if await pending.cancel(movie):
            return True, f"Canceled the watch for {movie.title}."
        return False, f"The watch for {movie.title} is already being delivered or has finished."
    return False, "No active movie watch matches that ID."


async def cancel_movie_watch_by_title(config: VoiceConfig, title: str) -> str:
    pending = pending_for(config)
    if pending is None:
        return "Movie watch management is not configured."
    from .voice_seerr import split_title
    requested_title, requested_year = split_title(title.strip())
    if not requested_title.strip():
        return "Say the exact movie title whose availability watch you want to stop."
    matches: list[PendingMovie] = []
    for movie in await pending.watching(recover=True):
        state = await pending.state(movie)
        if not state or state[0] not in {"watching", "ready", "decision", "approved"}:
            continue
        same_title = " ".join(movie.title.casefold().split()) == " ".join(requested_title.casefold().split())
        same_year = not requested_year or movie.year == requested_year
        if same_title and same_year:
            matches.append(movie)
    if not matches:
        return "There is no active availability watch for that exact movie title."
    if len(matches) > 1:
        return "More than one active watch matches. Say the exact movie title and release year."
    movie = matches[0]
    if not await pending.cancel(movie):
        return f"The watch for {movie.title} is already being delivered or has finished."
    return f"Stopped watching for {movie.title}. Any accepted Seerr request remains outstanding."


async def _wait_for_movie_watch_poll(pending: PendingMovies, poll_seconds: float) -> bool:
    """Wait for the next provider poll, returning early when every local watch stops.

    The durable watch database is shared by the worker and foreground voice
    commands. Check it periodically during the provider interval so a spoken
    cancellation in another process can stop an otherwise idle worker promptly.
    """
    loop = asyncio.get_running_loop()
    deadline = loop.time() + poll_seconds
    while True:
        remaining = deadline - loop.time()
        if remaining <= 0:
            return bool(await pending.watching(recover=True))
        await asyncio.sleep(min(0.25, remaining))
        if not await pending.watching(recover=True):
            return False


async def _play_seerr_catalog_offer(movie: PendingMovie, config: VoiceConfig) -> Result | None:
    """Play a Seerr acquisition through an exact configured Jellyfin offer.

    ``None`` means this deployment has no Jellyfin catalogue route and the
    legacy direct Jellyfin stream path should be used. Once a route is
    configured, discovery or playback uncertainty is returned as a Result and
    is not silently bypassed.
    """
    catalogs = [
        catalog for catalog in config.catalogs
        if catalog.provider.casefold() == "jellyfin"
        and "virtual-display" in catalog.destinations
    ]
    if not catalogs:
        return None
    routes = await find_catalog_routes(
        movie.title, catalogs, source="jellyfin", destination="virtual-display",
        receiver=config.catalog_receivers.get("virtual-display"),
    )
    if isinstance(routes, Result):
        return routes
    exact_routes = [
        route for route in routes
        if route.offer.subject in {f"tmdb:{movie.id}", f"movie:tmdb:{movie.id}"}
    ]
    if not exact_routes:
        return Result(Status.NOT_FOUND, "I couldn't verify a Jellyfin offer for the requested movie on this display.")
    return await play_routes(exact_routes, "virtual-display")


async def resume_movie_watches(config: VoiceConfig, token: str, interaction: Interaction) -> None:
    pending = pending_for(config)
    if not pending or not config.jellyfin or not config.seerr:
        raise ValueError("Configure pending_movies, Seerr and Jellyfin to resume movie watches.")
    jellyfin = config.jellyfin
    acquisition_binding = acquisition_runtime()
    acquisition_reconcile_attempts: dict[str, float] = {}

    async def ensure_acquisition_projection(movie: PendingMovie) -> None:
        if acquisition_binding is None:
            return
        index, principal_scope = acquisition_binding
        records = await asyncio.to_thread(
            index.list_acquisitions, principal_scope, work_id=movie.work_id,
        )
        existing = next((record for record in records if record.acquisition_id == movie.occurrence), None)
        if existing is not None:
            if existing.state == AcquisitionState.submitting:
                await asyncio.to_thread(
                    index.transition_acquisition,
                    movie.occurrence, principal_scope, AcquisitionState.unknown,
                    evidence="Recovered a provider submission without its outcome; automatic retry is disabled.",
                )
            return
        now = datetime.now(timezone.utc)
        record = AcquisitionRecord(
            acquisition_id=movie.occurrence,
            idempotency_key=movie.occurrence,
            principal_scope=principal_scope,
            work_id=movie.work_id,
            provider="seerr",
            state=AcquisitionState.submitting,
            created_at=now,
            updated_at=now,
        )
        await asyncio.to_thread(index.begin_acquisition, record)
        await asyncio.to_thread(
            index.transition_acquisition,
            movie.occurrence, principal_scope, AcquisitionState.unknown,
            evidence="Recovered a local watch without provider outcome evidence.",
            at=now,
        )
    router = MediaRouter(MediaRouterConfig(
        jellyfin_url=jellyfin.origin.rstrip("/"), jellyfin_api_key=token, jellyfin_user_id=jellyfin.user_id,
    ))
    external = config.seerr.watch_external_requests
    seerr_key = os.environ.get("OZMA_SEERR_API_KEY", "")
    seerr = (
        Seerr(config.seerr.origin, seerr_key, config.seerr.user_id)
        if external or (acquisition_binding is not None and seerr_key) else None
    )
    while True:
        if external and seerr:
            cursor = await pending.cursor()
            try:
                if cursor is None:
                    newest, _requested = await seerr.requested_movies(None)
                    await pending.cursor(newest)
                else:
                    newest, requested = await seerr.requested_movies(cursor)
                    for request_id, movie, clock in requested:
                        if clock > time() or clock + config.seerr.watch_seconds <= time():
                            continue
                        external_movie = PendingMovie(
                            movie.id, movie.title, movie.year, clock + config.seerr.watch_seconds,
                            clock + config.seerr.autoplay_seconds if config.seerr.autoplay_requested_movies else 0,
                            occurrence=f'seerr-request:{request_id}', external=True,
                        )
                        await pending.remember(external_movie)
                        if acquisition_binding is not None:
                            index, principal_scope = acquisition_binding
                            started_at = datetime.fromtimestamp(clock, timezone.utc)
                            acquisition, _created = await asyncio.to_thread(
                                index.begin_acquisition, AcquisitionRecord(
                                    acquisition_id=external_movie.occurrence,
                                    idempotency_key=external_movie.occurrence,
                                    principal_scope=principal_scope,
                                    work_id=external_movie.work_id,
                                    provider="seerr",
                                    state=AcquisitionState.submitting,
                                    created_at=started_at,
                                    updated_at=started_at,
                                )
                            )
                            # A restored request cursor can replay provider
                            # observations after the durable acquisition has
                            # already advanced. Reconcile submitting/unknown
                            # and refresh accepted evidence without regressing
                            # queued, imported, or playable work.
                            if acquisition.state in {
                                AcquisitionState.submitting,
                                AcquisitionState.unknown,
                                AcquisitionState.accepted,
                            }:
                                await asyncio.to_thread(
                                    index.transition_acquisition,
                                    external_movie.occurrence, principal_scope,
                                    AcquisitionState.accepted,
                                    provider_request_id=str(request_id),
                                    evidence="Observed in the authenticated Seerr request feed.",
                                    at=datetime.now(timezone.utc),
                                )
                    if newest != cursor:
                        await pending.cursor(newest)
            except SeerrError as exc:
                print(str(exc), file=sys.stderr)
        movies = await pending.watching(recover=True)
        if not movies and not external:
            return
        for movie in movies:
            await ensure_acquisition_projection(movie)
            reconcile_interval = min(max(config.seerr.poll_seconds * 5, 60), 300)
            last_reconciled = acquisition_reconcile_attempts.get(movie.occurrence, 0)
            if (
                acquisition_binding is not None and seerr is not None
                and time() - last_reconciled >= reconcile_interval
            ):
                acquisition_reconcile_attempts[movie.occurrence] = time()
                index, principal_scope = acquisition_binding
                records = await asyncio.to_thread(
                    index.list_acquisitions, principal_scope, work_id=movie.work_id,
                )
                acquisition = next(
                    (record for record in records if record.acquisition_id == movie.occurrence), None,
                )
                if acquisition is not None and acquisition.state == AcquisitionState.unknown:
                    try:
                        provider_status, already_requested = await seerr.status(
                            Movie(movie.id, movie.title, movie.year),
                        )
                    except SeerrError as exc:
                        print(str(exc), file=sys.stderr)
                    else:
                        if already_requested:
                            await asyncio.to_thread(
                                index.transition_acquisition,
                                movie.occurrence, principal_scope, AcquisitionState.accepted,
                                provider_request_id=getattr(seerr, "last_request_id", None),
                                evidence=f"Seerr status read confirmed a request or availability (status={provider_status!r}).",
                            )
            if (await pending.state(movie))[0] == 'watching':
                if movie.expires <= time():
                    await pending.claim(movie)
                    continue
                if not await movie_available(router, movie.title, movie.id):
                    continue
                if acquisition_binding is not None:
                    index, principal_scope = acquisition_binding
                    await asyncio.to_thread(
                        index.transition_acquisition,
                        movie.occurrence, principal_scope, AcquisitionState.imported,
                        evidence="Jellyfin reported the requested TMDB work available.",
                    )
                if not await pending.claim(movie):
                    continue

            async def play() -> str:
                try:
                    # A configured Jellyfin catalogue can hand the imported
                    # work to its declared receiver. Bind the offer to the
                    # Seerr TMDB identity before dispatch so a same-title
                    # edition cannot satisfy this watch. A launch receipt is
                    # returned to the user but does not advance acquisition;
                    # only verified playback below marks it playable.
                    result = await _play_seerr_catalog_offer(movie, config)
                    if result is not None:
                        if result.status == Status.FULFILLED and acquisition_binding is not None:
                            index, principal_scope = acquisition_binding
                            await asyncio.to_thread(
                                index.transition_acquisition,
                                movie.occurrence, principal_scope, AcquisitionState.playable,
                                evidence="Configured Jellyfin receiver verified playback of the requested TMDB work.",
                            )
                        return result.message
                    result = await play_movie_result(
                        movie.title, origin=jellyfin.origin, token=token, socket=jellyfin.display_socket,
                        user_id=jellyfin.user_id, tmdb_id=movie.id, replace=not movie.autoplay_until,
                        preferred_height=config.video_height, codec=config.video_codec, max_bitrate=config.video_max_bitrate,
                    )
                    if result.status == Status.FULFILLED and acquisition_binding is not None:
                        index, principal_scope = acquisition_binding
                        await asyncio.to_thread(
                            index.transition_acquisition,
                            movie.occurrence, principal_scope, AcquisitionState.playable,
                            evidence="Receiver reported loaded video with advancing playback position.",
                        )
                    return result.message
                except DisplayError as exc:
                    return str(exc)
            await pending.deliver(movie, interaction, play)
        if external:
            await asyncio.sleep(config.seerr.poll_seconds)
        elif not await _wait_for_movie_watch_poll(pending, config.seerr.poll_seconds):
            return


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
    watch_actions = parser.add_mutually_exclusive_group()
    watch_actions.add_argument("--resume-watches", action="store_true", help="Resume saved movie watches without recording an utterance")
    watch_actions.add_argument("--list-watches", action="store_true", help="List saved movie watches")
    watch_actions.add_argument("--cancel-watch", metavar="WATCH_ID", help="Cancel a saved movie watch by its listed ID")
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
        watch_management = args.resume_watches or args.list_watches or args.cancel_watch is not None
        if not any((config.bindings, config.jellyfin, config.frigate, config.intents, config.catalogs, config.live_media)):
            parser.error("Configure Home Assistant, Jellyfin, or Frigate.")
        if config.bindings and (not config.home_assistant_origin or not token):
            parser.error("Set the Home Assistant origin and OZMA_HA_TOKEN for Home Assistant bindings.")
        if config.jellyfin and not jellyfin_token and not watch_management:
            parser.error("Set OZMA_JELLYFIN_API_KEY for Jellyfin playback.")
        if config.seerr and (not config.jellyfin or not os.environ.get("OZMA_SEERR_API_KEY")) and not watch_management:
            parser.error("Seerr requires a Jellyfin configuration and OZMA_SEERR_API_KEY.")
        if watch_management and (
            args.wav or args.reply_wav or not pending_for(config)
            or args.correct_to or args.list_corrections or args.forget_correction
        ):
            parser.error("Watch management requires pending_movies, Seerr and Jellyfin, and cannot be combined with audio or correction options.")
        if args.correct_to and (
            not args.profile or not config.correction_store_path or args.correct_to not in config.intents
            or watch_management or args.list_corrections or args.forget_correction
        ):
            parser.error("Corrections require an explicit profile, a private correction store, and a configured intent key.")
        if args.list_corrections or args.forget_correction:
            if not args.profile or not config.correction_store_path or watch_management:
                parser.error("Managing corrections requires an explicit profile and private correction store.")
            forget = " ".join(args.forget_correction.casefold().split()).rstrip(".!?… ") if args.forget_correction else None
            print(json.dumps(correction_store(config.correction_store_path, args.profile, forget=forget), ensure_ascii=False))
            return 0
        audio = None if watch_management else read_utterance(args.wav) if args.wav else capture(config.microphone)
    except (OSError, EOFError, ValueError, sqlite3.Error, wave.Error, subprocess.TimeoutExpired) as exc:
        print(f"Could not start voice turn: {exc}", file=sys.stderr)
        return 1

    async def turn() -> int:
        if args.list_watches:
            try:
                print(json.dumps(await list_movie_watches(config), ensure_ascii=False))
            except (OSError, sqlite3.Error, ValueError) as exc:
                print(f"Could not list movie watches: {exc}", file=sys.stderr)
                return 1
            return 0
        if args.cancel_watch is not None:
            try:
                canceled, message = await cancel_movie_watch(config, args.cancel_watch)
            except (OSError, sqlite3.Error, ValueError) as exc:
                print(f"Could not cancel movie watch: {exc}", file=sys.stderr)
                return 1
            print(message)
            return 0 if canceled else 1
        if args.resume_watches:
            try:
                await resume_movie_watches(config, jellyfin_token, TerminalInteraction(config, use_microphone=False))
            except (OSError, sqlite3.Error, ValueError) as exc:
                print(f"Could not resume movie watches: {exc}", file=sys.stderr)
                return 1
            return 0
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
