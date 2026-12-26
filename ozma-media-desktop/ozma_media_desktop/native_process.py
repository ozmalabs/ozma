# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Non-blocking owner client for the existing Rust ``ozma-media-native`` CLI.

The GUI never implements playback itself. Catalog operations run as one-shot
``--json`` CLI commands and a single long-lived ``repl`` child owns playback
(lease, mpv, progress, intent reducer). All subprocess I/O runs on worker
threads; callers only exchange events through a queue.

Credential handling:
  * the bearer lives only in the private token file passed as ``--token-file``
    (the file is never read here, only its metadata is checked);
  * no token value is ever placed in argv, the child environment, event
    payloads or any file written by this package;
  * ``OZMA_MEDIA_TOKEN`` and other ``OZMA_MEDIA_*`` overrides are stripped from
    the child environment so the token file is the only authority.
"""
from __future__ import annotations

from collections import deque
from dataclasses import dataclass
import ipaddress
import json
import os
from pathlib import Path
import queue
import re
import shutil
import signal
import stat
import subprocess
import threading
import time
from typing import Any
from urllib.parse import urlsplit

APP_REPO_PARENT = Path(__file__).resolve().parents[2]

SCRUBBED_ENV_KEYS = (
    "OZMA_MEDIA_TOKEN",
    "OZMA_MEDIA_TOKEN_FILE",
    "OZMA_MEDIA_URL",
    "OZMA_MEDIA_STATE_DIR",
    "OZMA_MEDIA_DESTINATION",
    "OZMA_MEDIA_HEADLESS",
    "OZMA_MPV",
)

REPL_COMMAND_TIMEOUT = {
    "play": 40.0,
    "pause": 20.0,
    "resume": 20.0,
    "seek": 20.0,
    "stop": 25.0,
    "status": 12.0,
}


class NativeConfigError(ValueError):
    """Desktop configuration is invalid or unsafe."""


class NativeProcessError(RuntimeError):
    """A native child process operation failed."""


@dataclass(frozen=True)
class NativeConfig:
    native_bin: str
    base_url: str
    token_file: str
    state_dir: str | None = None
    destination: str | None = None
    mpv: str | None = None
    headless: bool = False

    def validate(self) -> None:
        """Fail closed before launching anything; never read token contents."""
        if not isinstance(self.native_bin, str) or not self.native_bin.strip():
            raise NativeConfigError("native binary path is required")
        resolved = resolve_native_bin(self.native_bin)
        if not resolved:
            raise NativeConfigError(f"native binary is not executable: {self.native_bin!r}")

        validate_base_url(self.base_url)
        validate_token_file(self.token_file)
        if self.state_dir is not None and not str(self.state_dir).strip():
            raise NativeConfigError("--state-dir must be non-empty when provided")
        if self.destination is not None and not str(self.destination).strip():
            raise NativeConfigError("--destination must be non-empty when provided")
        if self.mpv is not None and not str(self.mpv).strip():
            raise NativeConfigError("--mpv must be non-empty when provided")

    def binary_path(self) -> str:
        resolved = resolve_native_bin(self.native_bin)
        if not resolved:
            raise NativeConfigError(f"native binary is not executable: {self.native_bin!r}")
        return resolved

    def global_args(self) -> list[str]:
        args = [
            "--base-url",
            self.base_url.strip(),
            "--token-file",
            str(self.token_file),
            "--json",
        ]
        if self.state_dir:
            args += ["--state-dir", str(self.state_dir)]
        if self.destination:
            args += ["--destination", str(self.destination)]
        if self.mpv:
            args += ["--mpv", str(self.mpv)]
        if self.headless:
            args.append("--headless")
        return args

    def child_env(self) -> dict[str, str]:
        env = os.environ.copy()
        for key in SCRUBBED_ENV_KEYS:
            env.pop(key, None)
        return env


def is_loopback_host(host: str | None) -> bool:
    """True only for explicit loopback names/addresses (no DNS resolution)."""
    if not host:
        return False
    lowered = host.strip().lower().rstrip(".")
    if lowered == "localhost":
        return True
    try:
        return ipaddress.ip_address(lowered).is_loopback
    except ValueError:
        return False


def resolve_native_bin(explicit: str | None = None) -> str | None:
    """Resolve an executable path without a shell; returns None if missing.

    Precedence: explicit/``OZMA_MEDIA_NATIVE_BIN``, then ``PATH``, then the
    sibling Cargo release build (``target/release`` from ``make media-client``)
    and finally the sibling debug build.
    """
    candidate = explicit or os.environ.get("OZMA_MEDIA_NATIVE_BIN")
    if candidate:
        if os.sep in candidate or (os.altsep and os.altsep in candidate):
            path = Path(candidate).expanduser()
            if path.is_file() and os.access(path, os.X_OK):
                return str(path)
            return None
        return shutil.which(candidate)
    found = shutil.which("ozma-media-native")
    if found:
        return found
    for profile in ("release", "debug"):
        sibling = (
            APP_REPO_PARENT / "ozma-media-native" / "target" / profile / "ozma-media-native"
        )
        if sibling.is_file() and os.access(sibling, os.X_OK):
            return str(sibling)
    return None


def validate_base_url(url: str) -> None:
    if not isinstance(url, str) or not url.strip():
        raise NativeConfigError("controller URL is required (--base-url)")
    raw = url.strip()
    if any(ch.isspace() for ch in raw):
        raise NativeConfigError("controller URL must not contain whitespace")
    try:
        parts = urlsplit(raw)
        _ = parts.port
    except ValueError as exc:
        raise NativeConfigError(f"invalid controller URL: {exc}") from exc
    if parts.scheme not in ("http", "https"):
        raise NativeConfigError("controller URL must use http or https")
    if not parts.hostname:
        raise NativeConfigError("controller URL has no host")
    if parts.scheme == "http" and not is_loopback_host(parts.hostname):
        raise NativeConfigError(
            "plaintext http controller URLs are only allowed for loopback hosts; use https"
        )
    if parts.username is not None or parts.password is not None:
        raise NativeConfigError("controller URL must not embed credentials")
    if parts.query or parts.fragment:
        raise NativeConfigError("controller URL must not contain a query or fragment")
    if parts.path not in ("", "/"):
        raise NativeConfigError("controller URL must not contain a path prefix")


def validate_token_file(path: str) -> None:
    """Require a private (mode 0600 or stricter) regular file owned by us.

    The token contents are deliberately never opened or read here.
    """
    if not isinstance(path, str) or not path.strip():
        raise NativeConfigError("private token file is required (--token-file)")
    candidate = Path(path).expanduser()
    try:
        info = os.stat(candidate)
    except OSError as exc:
        raise NativeConfigError(f"cannot stat token file {candidate}: {exc}") from exc
    if not stat.S_ISREG(info.st_mode):
        raise NativeConfigError(f"token file {candidate} must be a regular file")
    if info.st_uid != os.geteuid():
        raise NativeConfigError(
            f"token file {candidate} must be owned by the current user"
        )
    mode = stat.S_IMODE(info.st_mode)
    if mode & 0o077:
        raise NativeConfigError(
            f"token file {candidate} has insecure mode {mode:o}; use chmod 600"
        )
    if info.st_size <= 0:
        raise NativeConfigError(f"token file {candidate} is empty")
    if info.st_size > 65536:
        raise NativeConfigError(f"token file {candidate} is unexpectedly large")


@dataclass(frozen=True)
class AudioTrack:
    """One audio track reported by ``ozma-media-native tracks <offer> --json``."""

    stream_index: int
    codec: str = ""
    language: str | None = None
    channels: int | None = None
    channel_layout: str | None = None
    default: bool = False


@dataclass(frozen=True)
class SubtitleTrack:
    """One subtitle track reported by ``tracks --json`` with HLS burn-in support."""

    stream_index: int
    codec: str | None = None
    kind: str | None = None
    language: str | None = None
    role: str | None = None
    forced: bool = False
    hearing_impaired: bool = False
    hls_burn_in_supported: bool = False
    hls_burn_in_reason: str | None = None

    @property
    def burn_in_reason_display(self) -> str:
        return self.hls_burn_in_reason or "This subtitle track is not supported for HLS burn-in."


@dataclass(frozen=True)
class Tracks:
    """Validated tracks response for one exact selected offer."""

    offer_id: str
    source_revision: str | None
    container: str | None
    video_codec: str | None
    audio_tracks: tuple[AudioTrack, ...]
    subtitle_tracks: tuple[SubtitleTrack, ...]


def _optional_text(value: Any) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str):
        raise ValueError("track field must be a string or null")
    stripped = value.strip()
    return stripped or None


def _falseish_bool(value: Any) -> bool:
    return value is True


def _stream_index(value: Any, label: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise ValueError(f"{label} stream_index must be an integer")
    if value < 0 or value > 100_000:
        raise ValueError(f"{label} stream_index must be between 0 and 100000")
    return value


def parse_tracks_payload(payload: Any, expected_offer_id: str | None = None) -> Tracks:
    """Validate the native ``tracks --json`` payload before showing it.

    Tracks are tied to one exact offer. A payload whose ``offer_id`` is missing
    or differs from the selected offer is rejected so a stale or mismatched
    response can never populate the picker.
    """
    if not isinstance(payload, dict):
        raise ValueError("tracks response must be a JSON object")
    offer_id = _optional_text(payload.get("offer_id"))
    if not offer_id:
        raise ValueError("tracks response is missing offer_id")
    if expected_offer_id is not None and offer_id != expected_offer_id:
        raise ValueError(
            f"tracks response offer_id {offer_id!r} does not match selected offer {expected_offer_id!r}"
        )
    source_revision = _optional_text(payload.get("source_revision"))
    container = _optional_text(payload.get("container"))
    video_codec = _optional_text(payload.get("video_codec"))
    raw_audio = payload.get("audio_tracks")
    raw_subtitles = payload.get("subtitle_tracks")
    if raw_audio is None:
        raw_audio = []
    if raw_subtitles is None:
        raw_subtitles = []
    if not isinstance(raw_audio, list):
        raise ValueError("tracks response audio_tracks must be an array")
    if not isinstance(raw_subtitles, list):
        raise ValueError("tracks response subtitle_tracks must be an array")

    audio_tracks: list[AudioTrack] = []
    seen_audio: set[int] = set()
    for index, item in enumerate(raw_audio):
        if not isinstance(item, dict):
            raise ValueError(f"audio track {index} must be an object")
        stream_index = _stream_index(item.get("stream_index"), f"audio track {index}")
        if stream_index in seen_audio:
            raise ValueError(f"duplicate audio stream_index {stream_index}")
        seen_audio.add(stream_index)
        codec = _optional_text(item.get("codec")) or ""
        language = _optional_text(item.get("language"))
        channels_raw = item.get("channels")
        if channels_raw is not None:
            if isinstance(channels_raw, bool) or not isinstance(channels_raw, int) or channels_raw < 0:
                raise ValueError(f"audio track {index} channels must be a non-negative integer or null")
        audio_tracks.append(
            AudioTrack(
                stream_index=stream_index,
                codec=codec,
                language=language,
                channels=channels_raw,
                channel_layout=_optional_text(item.get("channel_layout")),
                default=_falseish_bool(item.get("default")),
            )
        )

    subtitle_tracks: list[SubtitleTrack] = []
    seen_subtitles: set[int] = set()
    for index, item in enumerate(raw_subtitles):
        if not isinstance(item, dict):
            raise ValueError(f"subtitle track {index} must be an object")
        stream_index = _stream_index(item.get("stream_index"), f"subtitle track {index}")
        if stream_index in seen_subtitles:
            raise ValueError(f"duplicate subtitle stream_index {stream_index}")
        seen_subtitles.add(stream_index)
        supported = _falseish_bool(item.get("hls_burn_in_supported"))
        reason = _optional_text(item.get("hls_burn_in_reason"))
        if not supported and not reason:
            reason = "This subtitle track is not supported for HLS burn-in."
        subtitle_tracks.append(
            SubtitleTrack(
                stream_index=stream_index,
                codec=_optional_text(item.get("codec")),
                kind=_optional_text(item.get("kind")),
                language=_optional_text(item.get("language")),
                role=_optional_text(item.get("role")),
                forced=_falseish_bool(item.get("forced")),
                hearing_impaired=_falseish_bool(item.get("hearing_impaired")),
                hls_burn_in_supported=supported,
                hls_burn_in_reason=reason,
            )
        )
    return Tracks(
        offer_id=offer_id,
        source_revision=source_revision,
        container=container,
        video_codec=video_codec,
        audio_tracks=tuple(audio_tracks),
        subtitle_tracks=tuple(subtitle_tracks),
    )


@dataclass
class PlaybackStatus:
    """Observed status as printed by the native REPL (never optimistic)."""

    connected: bool = False
    state: str = "unknown"
    position_ms: int = 0
    duration_ms: int = 0
    offer_id: str = ""
    work_id: str = ""
    edition_id: str = ""
    provider_item_id: str = ""
    encoder_id: str = ""
    destination_id: str = ""
    owner_id: str = ""
    mpv_pid: int = 0
    lease_state: str = ""
    lease_generation: int = 0
    lease_next_sequence: int = 0
    lease_server_state: str = ""
    lease_session_id: str = ""
    lease_error: str = ""
    intent_state_name: str = ""
    intent_state: int = -1
    intent_generation: int = 0
    intent_sequence: int = 0
    intent_bound: bool = False
    hls_session_id: str = ""
    warnings: tuple[str, ...] = ()
    errors: tuple[str, ...] = ()
    raw_lines: tuple[str, ...] = ()
    observed_at: float = 0.0

    def is_active(self) -> bool:
        return self.connected and self.state in ("playing", "paused")

    def copy_disconnected(self, message: str = "") -> "PlaybackStatus":
        errors = list(self.errors)
        if message:
            errors.append(message)
        return PlaybackStatus(
            connected=False,
            state=self.state,
            position_ms=self.position_ms,
            duration_ms=self.duration_ms,
            offer_id=self.offer_id,
            work_id=self.work_id,
            edition_id=self.edition_id,
            provider_item_id=self.provider_item_id,
            encoder_id=self.encoder_id,
            destination_id=self.destination_id,
            owner_id=self.owner_id,
            mpv_pid=self.mpv_pid,
            lease_state=self.lease_state,
            lease_generation=self.lease_generation,
            lease_next_sequence=self.lease_next_sequence,
            lease_server_state=self.lease_server_state,
            lease_session_id=self.lease_session_id,
            lease_error=self.lease_error,
            intent_state_name=self.intent_state_name,
            intent_state=self.intent_state,
            intent_generation=self.intent_generation,
            intent_sequence=self.intent_sequence,
            intent_bound=self.intent_bound,
            hls_session_id=self.hls_session_id,
            warnings=self.warnings,
            errors=tuple(errors),
            raw_lines=self.raw_lines,
            observed_at=self.observed_at,
        )


_KV_TOKEN = re.compile(r"(?:^|\s)([A-Za-z_][A-Za-z0-9_]*)=")
_INTENT_RE = re.compile(
    r"^intent:\s+(?P<name>\S+)\s+\((?P<state>-?\d+)\)\s+generation=(?P<gen>\d+)\s+"
    r"sequence=(?P<seq>\d+)\s+bound=(?P<bound>true|false)"
)
_POS_RE = re.compile(r"^position_ms:\s+(?P<pos>\d+)\s+duration_ms:\s+(?P<dur>\d+)")


def _parse_kv_fields(segment: str) -> dict[str, str]:
    """Parse ``key=value`` fields, tolerating added fields and spaces in values.

    A value runs until the next `` identifier=`` boundary. This keeps the
    parser compatible with the native CLI's transport line, which may include
    extra fields such as ``audio_device=`` or destination names with spaces.
    """
    matches = list(_KV_TOKEN.finditer(segment))
    fields: dict[str, str] = {}
    for index, match in enumerate(matches):
        key = match.group(1)
        start = match.end()
        end = matches[index + 1].start() if index + 1 < len(matches) else len(segment)
        fields[key] = segment[start:end].strip()
    return fields


def parse_status_block(lines: list[str], connected: bool = True) -> PlaybackStatus:
    status = PlaybackStatus(connected=connected, observed_at=time.monotonic())
    warnings: list[str] = []
    errors: list[str] = []
    for raw in lines:
        line = raw.strip()
        if not line:
            continue
        if line.startswith("error: "):
            errors.append(line[len("error: "):])
        elif line.startswith("warning: "):
            warnings.append(line[len("warning: "):])
        elif line.startswith("state: "):
            rest = line[len("state: "):].strip()
            status.state = rest.split()[0] if rest else "unknown"
        elif _POS_RE.match(line):
            match = _POS_RE.match(line)
            assert match is not None
            status.position_ms = int(match.group("pos"))
            status.duration_ms = int(match.group("dur"))
        elif line.startswith("media:"):
            fields = _parse_kv_fields(line[len("media:"):])
            status.offer_id = fields.get("offer_id", "")
            status.work_id = fields.get("work_id", "")
            status.edition_id = fields.get("edition_id", "")
            status.provider_item_id = fields.get("source", "")
        elif line.startswith("transport:"):
            fields = _parse_kv_fields(line[len("transport:"):])
            status.encoder_id = fields.get("encoder_id", "")
            status.destination_id = fields.get("destination_id", "")
            status.owner_id = fields.get("owner_id", "")
            try:
                status.mpv_pid = int(fields.get("mpv_pid", "0") or "0")
            except ValueError:
                status.mpv_pid = 0
        elif line.startswith("lease:"):
            rest = line[len("lease:"):].strip()
            state_token = rest.split(None, 1)[0] if rest else ""
            status.lease_state = state_token
            remainder = rest[len(state_token):].strip()
            fields = _parse_kv_fields(remainder)
            try:
                status.lease_generation = int(fields.get("generation", "0") or "0")
            except ValueError:
                status.lease_generation = 0
            try:
                status.lease_next_sequence = int(fields.get("next_sequence", "0") or "0")
            except ValueError:
                status.lease_next_sequence = 0
            status.lease_server_state = fields.get("server_state", "")
            status.lease_session_id = fields.get("session", "")
            status.lease_error = fields.get("error", "")
        elif _INTENT_RE.match(line):
            match = _INTENT_RE.match(line)
            assert match is not None
            status.intent_state_name = match.group("name")
            status.intent_state = int(match.group("state"))
            status.intent_generation = int(match.group("gen"))
            status.intent_sequence = int(match.group("seq"))
            status.intent_bound = match.group("bound") == "true"
        elif line.startswith("hls_session_id: "):
            status.hls_session_id = line[len("hls_session_id: "):].strip()
    status.warnings = tuple(warnings)
    status.errors = tuple(errors)
    status.raw_lines = tuple(lines)
    return status


@dataclass(frozen=True)
class ReplCommand:
    task_id: str
    line: str
    kind: str


@dataclass
class _Event:
    payload: dict[str, Any]


class _ReplDisconnected(Exception):
    pass


class _ReplTimeout(Exception):
    pass


class ReplClient:
    """Owns one long-lived ``ozma-media-native repl`` child process."""

    def __init__(self, config: NativeConfig, events: "queue.Queue[dict[str, Any]]"):
        self.config = config
        self.events = events
        self._proc: subprocess.Popen[str] | None = None
        self._lines: "queue.Queue[str | None]" = queue.Queue()
        self._stderr_tail: deque[str] = deque(maxlen=20)
        self._cmd_queue: "queue.Queue[ReplCommand | None]" = queue.Queue()
        self._lock = threading.Lock()
        self._io_lock = threading.Lock()
        self._connected = False
        self._eof_handled = False
        self._status_wanted = False
        self._shutdown_requested = threading.Event()
        self._shutdown_launched = False
        self._shutdown_thread: threading.Thread | None = None
        self._worker: threading.Thread | None = None
        self._readers: list[threading.Thread] = []
        self._closed = False

    # -- lifecycle ---------------------------------------------------------
    def start(self) -> bool:
        try:
            binary = self.config.binary_path()
            args = [binary] + self.config.global_args() + ["repl"]
            proc = subprocess.Popen(
                args,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                bufsize=1,
                env=self.config.child_env(),
                start_new_session=(os.name == "posix"),
            )
        except (OSError, NativeConfigError) as exc:
            self._emit(
                {"type": "repl_state", "state": "disconnected", "message": f"cannot start playback owner: {exc}"}
            )
            return False
        self._proc = proc
        with self._lock:
            self._connected = True
        stdout_thread = threading.Thread(
            target=self._pump_stdout, name="ozma-media-repl-stdout", daemon=True
        )
        stderr_thread = threading.Thread(
            target=self._pump_stderr, name="ozma-media-repl-stderr", daemon=True
        )
        stdout_thread.start()
        stderr_thread.start()
        self._readers = [stdout_thread, stderr_thread]
        self._worker = threading.Thread(
            target=self._worker_loop, name="ozma-media-repl-worker", daemon=True
        )
        self._worker.start()
        self._emit({"type": "repl_state", "state": "connected", "message": "Playback owner started"})
        return True

    def submit(self, command: ReplCommand) -> None:
        if self._shutdown_requested.is_set():
            self._emit(
                {
                    "type": "command_result",
                    "task_id": command.task_id,
                    "kind": command.kind,
                    "ok": False,
                    "message": "Playback owner is closing.",
                    "raw": [],
                }
            )
            return
        self._cmd_queue.put(command)

    def request_status(self) -> None:
        with self._lock:
            if self._connected and not self._shutdown_requested.is_set() and not self._closed:
                self._status_wanted = True

    def is_alive(self) -> bool:
        with self._lock:
            connected = self._connected and not self._shutdown_requested.is_set() and not self._closed
        proc = self._proc
        return bool(connected and proc is not None and proc.poll() is None)

    def _take_status_wanted(self) -> bool:
        with self._lock:
            if not self._status_wanted:
                return False
            self._status_wanted = False
            return True

    def begin_shutdown(self) -> None:
        with self._lock:
            self._shutdown_requested.set()
            if self._shutdown_launched:
                return
            self._shutdown_launched = True
            self._status_wanted = False
            self._shutdown_thread = threading.Thread(
                target=self._shutdown_sequence, name="ozma-media-repl-shutdown", daemon=True
            )
            self._shutdown_thread.start()

    def wait_shutdown(self, timeout: float | None = None) -> None:
        thread = self._shutdown_thread
        if thread is not None:
            thread.join(timeout)

    # -- output pumps ------------------------------------------------------
    def _emit(self, payload: dict[str, Any]) -> None:
        self.events.put(payload)

    def _pump_stdout(self) -> None:
        proc = self._proc
        if proc is None or proc.stdout is None:
            return
        stream = proc.stdout
        try:
            for raw in stream:
                self._lines.put(raw.rstrip("\r\n"))
        except (OSError, ValueError):
            pass
        finally:
            try:
                stream.close()
            except OSError:
                pass
            self._lines.put(None)
            self._on_eof()

    def _pump_stderr(self) -> None:
        proc = self._proc
        if proc is None or proc.stderr is None:
            return
        stream = proc.stderr
        try:
            for raw in stream:
                line = raw.rstrip("\r\n")
                if line:
                    self._stderr_tail.append(line)
        except (OSError, ValueError):
            pass
        finally:
            try:
                stream.close()
            except OSError:
                pass

    def _on_eof(self) -> None:
        with self._lock:
            if self._eof_handled:
                return
            self._eof_handled = True
            self._connected = False
            self._status_wanted = False
            shutting_down = self._shutdown_requested.is_set() or self._closed
        if shutting_down:
            return
        proc = self._proc
        returncode: int | None = None
        if proc is not None:
            try:
                returncode = proc.wait(timeout=0.25)
            except subprocess.TimeoutExpired:
                returncode = proc.poll()
        detail = ""
        if self._stderr_tail:
            detail = self._stderr_tail[-1].strip()
        message = "Playback owner disconnected"
        if returncode is not None:
            message += f" (exit {returncode})"
        if detail:
            message += f": {detail}"
        self._emit({"type": "repl_state", "state": "disconnected", "message": message})

    # -- worker ------------------------------------------------------------
    def _worker_loop(self) -> None:
        while True:
            if self._shutdown_requested.is_set():
                break
            try:
                command = self._cmd_queue.get(timeout=0.05)
            except queue.Empty:
                if self._take_status_wanted() and self._connected:
                    self._run_status()
                continue
            if command is None:
                break
            try:
                self._run_command(command)
            except _ReplDisconnected:
                if not self._shutdown_requested.is_set():
                    self._emit(
                        {
                            "type": "command_result",
                            "task_id": command.task_id,
                            "kind": command.kind,
                            "ok": False,
                            "message": "Playback owner disconnected before the command completed.",
                            "raw": [],
                        }
                    )
                if not self._connected:
                    break
            except _ReplTimeout:
                if not self._shutdown_requested.is_set():
                    self._emit(
                        {
                            "type": "repl_error",
                            "message": f"Timed out waiting for playback owner reply to {command.kind}.",
                        }
                    )
            if self._shutdown_requested.is_set():
                break
            if self._take_status_wanted() and self._connected:
                self._run_status()

    def _send_line(self, line: str) -> None:
        proc = self._proc
        if proc is None or proc.stdin is None:
            raise _ReplDisconnected()
        with self._lock:
            if not self._connected or self._shutdown_requested.is_set():
                raise _ReplDisconnected()
        try:
            with self._io_lock:
                proc.stdin.write(line + "\n")
                proc.stdin.flush()
        except (BrokenPipeError, OSError, ValueError) as exc:
            raise _ReplDisconnected() from exc

    @staticmethod
    def _frame_predicate(kind: str):
        if kind == "play":
            return lambda line: line.startswith("intent: ") or line.startswith("error: ")
        if kind in ("pause", "resume"):
            return lambda line: line.startswith("state: ") or line.startswith("error: ")
        if kind == "seek":
            return lambda line: line.startswith("seeked ") or line.startswith("error: ")
        if kind == "stop":
            return lambda line: line.startswith("stopped ") or line.startswith("error: ")
        if kind == "status":
            return lambda line: line.startswith("intent: ") or line == "state: idle"
        return lambda line: line.startswith("error: ")

    def _read_until(self, kind: str, timeout: float) -> list[str]:
        predicate = self._frame_predicate(kind)
        deadline = time.monotonic() + timeout
        lines: list[str] = []
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise _ReplTimeout()
            try:
                item = self._lines.get(timeout=min(remaining, 0.2))
            except queue.Empty:
                if self._shutdown_requested.is_set():
                    raise _ReplDisconnected()
                continue
            if item is None:
                raise _ReplDisconnected()
            lines.append(item)
            if predicate(item):
                break
        # Collect immediately following detail lines (warnings, HLS ids) that
        # the CLI prints without another delimiter.
        if kind in ("play", "status") and not lines[-1].startswith("error: ") and lines[-1] != "state: idle":
            while True:
                try:
                    extra = self._lines.get(timeout=0.08)
                except queue.Empty:
                    break
                if extra is None:
                    raise _ReplDisconnected()
                lines.append(extra)
                if extra.startswith("intent: "):
                    continue
        return lines

    def _run_status(self) -> None:
        try:
            self._send_line("status")
            lines = self._read_until("status", REPL_COMMAND_TIMEOUT["status"])
        except _ReplDisconnected:
            return
        except _ReplTimeout:
            if not self._shutdown_requested.is_set() and self._connected:
                self._emit({"type": "repl_error", "message": "Timed out waiting for observed playback status."})
            return
        if self._shutdown_requested.is_set():
            return
        status = parse_status_block(lines, connected=True)
        self._emit({"type": "status", "status": status})

    @staticmethod
    def _command_outcome(kind: str, lines: list[str]) -> tuple[bool, str]:
        stripped = [line.strip() for line in lines if line.strip()]
        errors = [line[len("error: "):] for line in stripped if line.startswith("error: ")]
        if errors:
            return False, errors[-1] or "playback owner reported an error"
        if kind == "play":
            for line in stripped:
                if line.startswith("intent: "):
                    playing = next((l for l in stripped if l.startswith("playing ")), "")
                    return True, playing or "Playback requested"
        elif kind == "pause":
            for line in stripped:
                if line.startswith("state: ") and "position_ms:" in line:
                    return True, line
        elif kind == "resume":
            for line in stripped:
                if line.startswith("state: ") and "position_ms:" in line:
                    return True, line
        elif kind == "seek":
            for line in stripped:
                if line.startswith("seeked "):
                    return True, line
        elif kind == "stop":
            for line in stripped:
                if line.startswith("stopped "):
                    return True, line
        return False, "unexpected reply from playback owner: " + " | ".join(stripped[-2:])

    def _run_command(self, command: ReplCommand) -> None:
        kind = command.kind
        timeout = REPL_COMMAND_TIMEOUT.get(kind, 20.0)
        try:
            self._send_line(command.line)
            lines = self._read_until(kind, timeout)
        except _ReplTimeout:
            self._emit(
                {
                    "type": "command_result",
                    "task_id": command.task_id,
                    "kind": kind,
                    "ok": False,
                    "message": f"Timed out waiting for playback owner reply to {kind}.",
                    "raw": [],
                }
            )
            return
        except _ReplDisconnected:
            raise
        if self._shutdown_requested.is_set():
            return
        ok, message = self._command_outcome(kind, lines)
        self._emit(
            {
                "type": "command_result",
                "task_id": command.task_id,
                "kind": kind,
                "ok": ok,
                "message": message,
                "raw": lines,
            }
        )
        with self._lock:
            if self._connected:
                self._status_wanted = True

    # -- shutdown ----------------------------------------------------------
    def _signal_group(self, sig: int) -> None:
        proc = self._proc
        if proc is None:
            return
        try:
            if os.name == "posix":
                os.killpg(proc.pid, sig)
            else:  # pragma: no cover - non-POSIX fallback
                proc.terminate() if sig == signal.SIGTERM else proc.kill()
        except (ProcessLookupError, PermissionError, OSError):
            pass

    def _shutdown_sequence(self) -> None:
        proc = self._proc
        if proc is not None:
            # Send stop + quit without waiting for a reply, then close stdin so
            # the CLI also observes EOF and runs its own teardown path.
            if proc.poll() is None:
                if proc.stdin is not None:
                    try:
                        with self._io_lock:
                            with self._lock:
                                connected = self._connected
                            if connected:
                                proc.stdin.write("stop\nquit\n")
                                proc.stdin.flush()
                            try:
                                proc.stdin.close()
                            except (BrokenPipeError, OSError, ValueError):
                                pass
                    except (BrokenPipeError, OSError, ValueError):
                        pass
                try:
                    proc.wait(timeout=4.0)
                except subprocess.TimeoutExpired:
                    self._signal_group(signal.SIGTERM)
                    try:
                        proc.wait(timeout=2.0)
                    except subprocess.TimeoutExpired:
                        self._signal_group(signal.SIGKILL)
                        try:
                            proc.wait(timeout=2.0)
                        except subprocess.TimeoutExpired:
                            pass
            else:
                try:
                    proc.wait(timeout=1.0)
                except subprocess.TimeoutExpired:
                    pass
            if proc.poll() is None:
                self._signal_group(signal.SIGKILL)
                try:
                    proc.wait(timeout=1.0)
                except subprocess.TimeoutExpired:
                    pass
            for handle in (proc.stdin, proc.stdout, proc.stderr):
                if handle is not None:
                    try:
                        handle.close()
                    except (OSError, ValueError):
                        pass
        for thread in self._readers:
            thread.join(timeout=1.0)
        if self._worker is not None:
            self._worker.join(timeout=1.0)
        with self._lock:
            self._connected = False
            self._closed = True


class CatalogWorker:
    """Runs one-shot ``browse`` / ``search`` / ``select`` JSON commands."""

    def __init__(self, config: NativeConfig, events: "queue.Queue[dict[str, Any]]"):
        self.config = config
        self.events = events
        self._queue: "queue.Queue[dict[str, Any] | None]" = queue.Queue()
        self._lock = threading.Lock()
        self._proc: subprocess.Popen[str] | None = None
        self._shutdown_requested = threading.Event()
        self._thread: threading.Thread | None = None
        self._closed = False

    def start(self) -> None:
        self._thread = threading.Thread(
            target=self._loop, name="ozma-media-catalog-worker", daemon=True
        )
        self._thread.start()

    def submit(self, request: dict[str, Any]) -> None:
        if self._shutdown_requested.is_set():
            self._emit_result(request, False, None, "Playback/catalog client is closing.")
            return
        self._queue.put(request)

    def _emit_result(self, request: dict[str, Any], ok: bool, data: Any, message: str) -> None:
        self.events.put(
            {
                "type": "catalog_result",
                "action": request.get("action"),
                "request_id": request.get("request_id"),
                "request": {
                    key: value for key, value in request.items() if key not in ("action", "request_id")
                },
                "ok": ok,
                "data": data,
                "message": message,
            }
        )

    def _loop(self) -> None:
        while True:
            try:
                request = self._queue.get(timeout=0.05)
            except queue.Empty:
                if self._shutdown_requested.is_set():
                    break
                continue
            if request is None:
                break
            if self._shutdown_requested.is_set():
                self._emit_result(request, False, None, "Closing.")
                break
            self._run_request(request)
            if self._shutdown_requested.is_set():
                break

    def _run_request(self, request: dict[str, Any]) -> None:
        action = request.get("action")
        if action in ("browse", "continue-watching"):
            tail = [action, "--json"]
        elif action == "search":
            query = str(request.get("query", "")).strip()
            if not query:
                self._emit_result(request, False, None, "Enter a search query.")
                return
            tail = ["search", query, "--mode", "substring", "--json"]
        elif action == "select":
            work_id = str(request.get("work_id", "")).strip()
            edition_id = str(request.get("edition_id", "")).strip()
            if not work_id:
                self._emit_result(request, False, None, "Select a work id first.")
                return
            if not edition_id:
                self._emit_result(request, False, None, "An exact edition id is required.")
                return
            tail = ["select", work_id, "--edition", edition_id, "--json"]
        elif action == "tracks":
            offer_id = str(request.get("offer_id", "")).strip()
            if not offer_id:
                self._emit_result(request, False, None, "An exact offer id is required for tracks.")
                return
            if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in offer_id) or offer_id.startswith("-"):
                self._emit_result(request, False, None, "Offer id is not a safe tracks argument.")
                return
            tail = ["tracks", offer_id, "--json"]
        else:
            self._emit_result(request, False, None, f"Unknown catalog action {action!r}.")
            return
        try:
            binary = self.config.binary_path()
            args = [binary] + self.config.global_args() + tail
            proc = subprocess.Popen(
                args,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                env=self.config.child_env(),
                start_new_session=(os.name == "posix"),
            )
        except (OSError, NativeConfigError) as exc:
            self._emit_result(request, False, None, f"Cannot query catalog: {exc}")
            return
        with self._lock:
            self._proc = proc
        try:
            try:
                stdout, stderr = proc.communicate(timeout=65.0)
            except subprocess.TimeoutExpired:
                self._terminate_proc(proc)
                stdout, stderr = proc.communicate()
                self._emit_result(request, False, None, f"Catalog {action} timed out.")
                return
        finally:
            with self._lock:
                self._proc = None
        if self._shutdown_requested.is_set():
            self._emit_result(request, False, None, "Closing.")
            return
        if proc.returncode != 0:
            detail = stderr.strip().splitlines()[-1] if stderr.strip() else ""
            if detail.startswith("error: "):
                detail = detail[len("error: "):]
            self._emit_result(
                request, False, None, detail or f"Catalog {action} failed (exit {proc.returncode})."
            )
            return
        try:
            data = json.loads(stdout)
        except ValueError as exc:
            self._emit_result(request, False, None, f"Catalog {action} returned invalid JSON: {exc}")
            return
        if not isinstance(data, dict):
            self._emit_result(request, False, None, f"Catalog {action} returned an unexpected JSON shape.")
            return
        self._emit_result(request, True, data, f"Catalog {action} succeeded.")

    def _terminate_proc(self, proc: subprocess.Popen[str]) -> None:
        if proc.poll() is not None:
            return
        try:
            if os.name == "posix":
                os.killpg(proc.pid, signal.SIGTERM)
            else:  # pragma: no cover
                proc.terminate()
        except (ProcessLookupError, PermissionError, OSError):
            pass
        try:
            proc.wait(timeout=1.5)
        except subprocess.TimeoutExpired:
            try:
                if os.name == "posix":
                    os.killpg(proc.pid, signal.SIGKILL)
                else:  # pragma: no cover
                    proc.kill()
            except (ProcessLookupError, PermissionError, OSError):
                pass
            try:
                proc.wait(timeout=1.0)
            except subprocess.TimeoutExpired:
                pass

    def begin_shutdown(self) -> None:
        self._shutdown_requested.set()
        self._queue.put(None)
        with self._lock:
            proc = self._proc
        if proc is not None:
            self._terminate_proc(proc)

    def wait_shutdown(self, timeout: float | None = None) -> None:
        if self._thread is not None:
            self._thread.join(timeout)
        with self._lock:
            self._closed = True


class TracksWorker:
    """Runs one-shot ``tracks <offer_id> --json`` queries concurrently.

    Each request gets its own short-lived native child and worker thread so a
    slow stale track query never blocks a newer exact-edition selection or
    track refresh. The desktop validates request ids and offer ids before
    applying any result.
    """

    def __init__(self, config: NativeConfig, events: "queue.Queue[dict[str, Any]]"):
        self.config = config
        self.events = events
        self._lock = threading.Lock()
        self._shutdown_requested = threading.Event()
        self._procs: set[subprocess.Popen[str]] = set()
        self._threads: set[threading.Thread] = set()
        self._closed = False
        self._started = False

    def start(self) -> None:
        with self._lock:
            self._started = True

    def submit(self, request: dict[str, Any]) -> None:
        if self._shutdown_requested.is_set() or self._closed:
            self._emit_result(request, False, None, "Tracks client is closing.")
            return
        normalized = dict(request)
        normalized.setdefault("action", "tracks")
        thread = threading.Thread(
            target=self._run,
            args=(normalized,),
            name="ozma-media-tracks-request",
            daemon=True,
        )
        with self._lock:
            if self._shutdown_requested.is_set() or self._closed:
                self._emit_result(normalized, False, None, "Tracks client is closing.")
                return
            self._threads.add(thread)
        thread.start()

    def _emit_result(self, request: dict[str, Any], ok: bool, data: Any, message: str) -> None:
        self.events.put(
            {
                "type": "catalog_result",
                "action": request.get("action", "tracks"),
                "request_id": request.get("request_id"),
                "request": {
                    key: value for key, value in request.items() if key not in ("action", "request_id")
                },
                "ok": ok,
                "data": data,
                "message": message,
            }
        )

    def _run(self, request: dict[str, Any]) -> None:
        action = request.get("action", "tracks")
        offer_id = str(request.get("offer_id", "")).strip()
        try:
            if not offer_id:
                self._emit_result(request, False, None, "An exact offer id is required for tracks.")
                return
            if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in offer_id) or offer_id.startswith("-"):
                self._emit_result(request, False, None, "Offer id is not a safe tracks argument.")
                return
            try:
                binary = self.config.binary_path()
                args = [binary] + self.config.global_args() + ["tracks", offer_id, "--json"]
                proc = subprocess.Popen(
                    args,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    env=self.config.child_env(),
                    start_new_session=(os.name == "posix"),
                )
            except (OSError, NativeConfigError) as exc:
                self._emit_result(request, False, None, f"Cannot query tracks: {exc}")
                return
            with self._lock:
                self._procs.add(proc)
                shutdown_now = self._shutdown_requested.is_set()
            if shutdown_now:
                self._terminate_proc(proc)
            try:
                try:
                    stdout, stderr = proc.communicate(timeout=65.0)
                except subprocess.TimeoutExpired:
                    self._terminate_proc(proc)
                    stdout, stderr = proc.communicate()
                    self._emit_result(request, False, None, "Tracks query timed out.")
                    return
            finally:
                with self._lock:
                    self._procs.discard(proc)
            if self._shutdown_requested.is_set() or self._closed:
                self._emit_result(request, False, None, "Closing.")
                return
            if proc.returncode != 0:
                detail = stderr.strip().splitlines()[-1] if stderr.strip() else ""
                if detail.startswith("error: "):
                    detail = detail[len("error: "):]
                self._emit_result(
                    request, False, None, detail or f"Tracks {action} failed (exit {proc.returncode})."
                )
                return
            try:
                data = json.loads(stdout)
            except ValueError as exc:
                self._emit_result(request, False, None, f"Tracks {action} returned invalid JSON: {exc}")
                return
            if not isinstance(data, dict):
                self._emit_result(request, False, None, f"Tracks {action} returned an unexpected JSON shape.")
                return
            self._emit_result(request, True, data, f"Tracks {action} succeeded.")
        finally:
            with self._lock:
                self._threads.discard(threading.current_thread())

    @staticmethod
    def _terminate_proc(proc: subprocess.Popen[str]) -> None:
        if proc.poll() is not None:
            return
        try:
            if os.name == "posix":
                os.killpg(proc.pid, signal.SIGTERM)
            else:  # pragma: no cover
                proc.terminate()
        except (ProcessLookupError, PermissionError, OSError):
            pass
        try:
            proc.wait(timeout=1.5)
        except subprocess.TimeoutExpired:
            try:
                if os.name == "posix":
                    os.killpg(proc.pid, signal.SIGKILL)
                else:  # pragma: no cover
                    proc.kill()
            except (ProcessLookupError, PermissionError, OSError):
                pass
            try:
                proc.wait(timeout=1.0)
            except subprocess.TimeoutExpired:
                pass

    def begin_shutdown(self) -> None:
        self._shutdown_requested.set()
        with self._lock:
            procs = list(self._procs)
            threads = list(self._threads)
        for proc in procs:
            self._terminate_proc(proc)
        # The closer joins threads on its own background thread; do not block
        # the Tk thread.
        with self._lock:
            self._closed = True
            self._join_threads = threads

    def wait_shutdown(self, timeout: float | None = None) -> None:
        with self._lock:
            threads = list(getattr(self, "_join_threads", self._threads))
            self._closed = True
        deadline = None if timeout is None else time.monotonic() + timeout
        for thread in threads:
            if thread is threading.current_thread():
                continue
            remaining = None if deadline is None else max(0.0, deadline - time.monotonic())
            thread.join(remaining)


class NativeBackend:
    """Facade used by the Tk app; all methods are non-blocking."""

    def __init__(self, config: NativeConfig, events: "queue.Queue[dict[str, Any]] | None" = None):
        config.validate()
        self.config = config
        self.events: "queue.Queue[dict[str, Any]]" = events if events is not None else queue.Queue()
        self.repl = ReplClient(config, self.events)
        self.catalog = CatalogWorker(config, self.events)
        self.tracks = TracksWorker(config, self.events)
        self._lock = threading.Lock()
        self._shutdown_started = False
        self._shutdown_complete = threading.Event()
        self._started = False

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
            self._started = True
        self.catalog.start()
        self.tracks.start()
        self.repl.start()

    def request_status(self) -> None:
        self.repl.request_status()

    def submit_control(self, task_id: str, line: str, kind: str) -> None:
        self.repl.submit(ReplCommand(task_id=task_id, line=line, kind=kind))

    def submit_catalog(self, action: str, request_id: str, **fields: Any) -> None:
        request = {"action": action, "request_id": request_id}
        request.update(fields)
        self.catalog.submit(request)

    def submit_tracks(self, offer_id: str, request_id: str) -> None:
        self.tracks.submit(
            {"action": "tracks", "request_id": request_id, "offer_id": offer_id}
        )

    def reconnect_owner(self) -> bool:
        """Explicitly start a fresh playback owner after the old one exited.

        Never replays playback and refuses to replace a still-connected owner.
        The caller remains responsible for requesting fresh observed status.
        """
        with self._lock:
            if self._shutdown_started or self._shutdown_complete.is_set():
                return False
            old = self.repl
            if old.is_alive():
                return False
            new = ReplClient(self.config, self.events)
            self.repl = new
        old.begin_shutdown()
        return new.start()

    def shutdown(self) -> None:
        """Begin safe shutdown on background threads; never blocks the caller."""
        with self._lock:
            if self._shutdown_started:
                return
            self._shutdown_started = True

        def closer() -> None:
            try:
                self.repl.begin_shutdown()
                self.catalog.begin_shutdown()
                self.tracks.begin_shutdown()
                self.repl.wait_shutdown(timeout=10.0)
                self.catalog.wait_shutdown(timeout=5.0)
                self.tracks.wait_shutdown(timeout=5.0)
            finally:
                self._shutdown_complete.set()
                self.events.put({"type": "shutdown_complete"})

        threading.Thread(target=closer, name="ozma-media-backend-shutdown", daemon=True).start()

    def wait_shutdown(self, timeout: float | None = None) -> bool:
        return self._shutdown_complete.wait(timeout)
