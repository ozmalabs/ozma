# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Process-local playback owner session protocol.

The controller issues short-lived, opaque leases to a single playback owner
for one exact, currently authorized delivery offer.  The registry is held in
controller process memory only; it is intentionally not persisted.

Limitations
-----------
* Single controller process only.  There is no cross-process or cross-replica
  coordination; an active writer is exclusive only within one controller
  process.
* Leases do not survive a restart.  Every old session id and lease token is
  rejected after restart (fail closed) rather than being rehydrated from disk.
* The controller's monotonic clock governs lease expiry.  Only a valid
  ``heartbeat`` event renews a lease; observed state events do not.
* ``GET /api/v1/media/playback`` exposes observed state only.  It never
  returns the lease token or a token hash.
* Offer/grant authority continues to live in the media index; this registry
  does not replace the index's active-grant revalidation.
"""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import hmac
import math
import secrets
import threading
import time
from typing import Any, Callable, Mapping

LEASE_TTL_SECONDS = 60.0
MAX_SESSIONS = 4096
MAX_IDENTIFIER_LENGTH = 256
MAX_LEASE_TOKEN_LENGTH = 512
MAX_SEQUENCE = (1 << 63) - 1
MAX_POSITION_MS = (1 << 53) - 1

PLAYBACK_EVENTS = frozenset({
    "playing", "paused", "seeked", "ended", "failed",
    "heartbeat", "closed", "lost",
})
# Terminal events stop accepting further events and release the exclusive
# viewer+owner writer slot.  ``closed`` and ``lost`` are explicit releases;
# ``ended`` and ``failed`` are also terminal states and must not wedge an owner
# until TTL expiry.
TERMINAL_EVENTS = frozenset({"ended", "failed", "closed", "lost"})
INITIAL_STATE = "opening"
_OFFER_BINDING_FIELDS = (
    "offer_id", "work_id", "edition_id", "rendition_id", "provider",
    "provider_item_id", "principal_scope", "source_revision",
)


class PlaybackError(Exception):
    """Public, secret-free protocol error with an HTTP status suggestion."""

    def __init__(self, message: str, *, status_code: int = 400) -> None:
        super().__init__(message)
        self.message = message
        self.status_code = status_code


class PlaybackValidationError(PlaybackError):
    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=422)


class PlaybackNotFoundError(PlaybackError):
    def __init__(self, message: str = "Playback session is unavailable") -> None:
        super().__init__(message, status_code=404)


class PlaybackForbiddenError(PlaybackError):
    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=403)


class PlaybackConflictError(PlaybackError):
    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=409)


class PlaybackUnavailableError(PlaybackError):
    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=503)


@dataclass(frozen=True)
class OpenedPlaybackSession:
    session_id: str
    generation: int
    lease_token: str


@dataclass(frozen=True)
class PlaybackObservedState:
    session_id: str
    offer_id: str
    owner_id: str
    encoder_id: str
    destination_id: str
    state: str
    generation: int
    sequence: int
    position_ms: int
    active: bool
    expired: bool = False

    def event_response(self) -> dict[str, Any]:
        return {
            "state": self.state,
            "generation": self.generation,
            "sequence": self.sequence,
        }

    def to_dict(self) -> dict[str, Any]:
        # Never include the lease token or any digest of it.
        return {
            "session_id": self.session_id,
            "offer_id": self.offer_id,
            "owner_id": self.owner_id,
            "encoder_id": self.encoder_id,
            "destination_id": self.destination_id,
            "state": self.state,
            "generation": self.generation,
            "sequence": self.sequence,
            "position_ms": self.position_ms,
            "active": self.active,
            "expired": self.expired,
        }


@dataclass(frozen=True)
class PlaybackSessionBinding:
    """Internal binding used to revalidate the exact session/offer/grant."""

    session_id: str
    generation: int
    offer: Any
    offer_id: str
    grant_id: str | None
    offer_binding: tuple[tuple[str, Any], ...]
    owner_id: str
    encoder_id: str
    destination_id: str


@dataclass
class _PlaybackLease:
    session_id: str
    generation: int
    token_digest: bytes
    principal_scope: str
    principal_user_id: str
    owner_key: tuple[str, str, str]
    offer_id: str
    offer: Any
    offer_binding: tuple[tuple[str, Any], ...]
    grant_id: str | None
    owner_id: str
    encoder_id: str
    destination_id: str
    state: str
    last_sequence: int | None
    position_ms: int
    active: bool
    expired: bool
    invalidated: bool
    created_at: float
    updated_at: float
    expires_at: float


def _is_strict_int(value: Any) -> bool:
    return type(value) is int


def _has_forbidden_characters(value: str) -> bool:
    for char in value:
        codepoint = ord(char)
        if codepoint < 32 or codepoint == 127:
            return True
        if 0xD800 <= codepoint <= 0xDFFF:
            return True
    return False


def validate_identifier(value: Any, name: str) -> str:
    if (
        type(value) is not str
        or not value
        or len(value) > MAX_IDENTIFIER_LENGTH
        or not value.strip()
        or _has_forbidden_characters(value)
    ):
        raise PlaybackValidationError(f"{name} is invalid")
    return value


def validate_lease_token(value: Any) -> str:
    if (
        type(value) is not str
        or not value
        or len(value) > MAX_LEASE_TOKEN_LENGTH
        or _has_forbidden_characters(value)
    ):
        raise PlaybackValidationError("lease_token is invalid")
    return value


def validate_generation(value: Any) -> int:
    if not _is_strict_int(value) or not 1 <= value <= MAX_SEQUENCE:
        raise PlaybackValidationError("generation is invalid")
    return value


def validate_sequence(value: Any) -> int:
    if not _is_strict_int(value) or not 1 <= value <= MAX_SEQUENCE:
        raise PlaybackValidationError("sequence is invalid")
    return value


def validate_position_ms(value: Any) -> int:
    if not _is_strict_int(value) or not 0 <= value <= MAX_POSITION_MS:
        raise PlaybackValidationError("position_ms is invalid")
    return value


def validate_event(value: Any) -> str:
    if type(value) is not str or value not in PLAYBACK_EVENTS:
        raise PlaybackValidationError("event is invalid")
    return value


def _offer_binding(offer_id: str, offer: Any, supplied: Any = None) -> tuple[tuple[str, Any], ...]:
    if supplied is not None:
        if isinstance(supplied, Mapping):
            items = tuple(sorted((str(key), value) for key, value in supplied.items()))
        elif isinstance(supplied, (tuple, list)):
            try:
                items = tuple(sorted((str(key), value) for key, value in supplied))
            except (TypeError, ValueError) as exc:
                raise PlaybackValidationError("offer binding is invalid") from exc
        else:
            raise PlaybackValidationError("offer binding is invalid")
        bound = dict(items)
        if bound.get("offer_id") != offer_id:
            raise PlaybackValidationError("offer binding is invalid")
        return items
    bound_fields: list[tuple[str, Any]] = []
    for field in _OFFER_BINDING_FIELDS:
        if hasattr(offer, field):
            bound_fields.append((field, getattr(offer, field)))
    if not any(key == "offer_id" for key, _ in bound_fields):
        bound_fields.insert(0, ("offer_id", offer_id))
    return tuple(bound_fields)


def _token_digest(token: str) -> bytes:
    return hashlib.sha256(token.encode("utf-8")).digest()


def _validate_registry_options(
    ttl_seconds: float,
    max_sessions: int,
    clock: Callable[[], float] | None,
) -> float:
    """Validate the common registry constructor options."""
    if (
        isinstance(ttl_seconds, bool)
        or not isinstance(ttl_seconds, (int, float))
        or not 0 < float(ttl_seconds) <= LEASE_TTL_SECONDS
    ):
        raise ValueError("Playback lease TTL must be greater than zero and at most 60 seconds.")
    if not _is_strict_int(max_sessions) or max_sessions <= 0:
        raise ValueError("Playback session capacity must be a positive integer.")
    if clock is not None and not callable(clock):
        raise ValueError("Playback clock must be callable.")
    return float(ttl_seconds)


def _registry_now(clock: Callable[[], float] | None) -> float:
    """Read one finite clock value; callers hold their registry lock/tx."""
    value = clock() if clock is not None else time.monotonic()
    if (
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(float(value))
    ):
        raise PlaybackUnavailableError("Playback clock is unavailable")
    return float(value)


def _verify_lease_token(lease: _PlaybackLease, token: str) -> bool:
    return hmac.compare_digest(_token_digest(token), lease.token_digest)


def _expire_lease(lease: _PlaybackLease, now: float) -> bool:
    """Mark a lease expired at ``now``; returns True when it changed."""
    if not lease.expired and lease.expires_at <= now:
        lease.expired = True
        lease.active = False
        return True
    return False


def _apply_playback_event(
    lease: _PlaybackLease,
    *,
    event: str,
    sequence: int,
    position_ms: int,
    now: float,
    ttl_seconds: float,
) -> None:
    """Apply one validated event to an active, non-expired lease.

    Both the process-local and SQLite registries call this shared reducer so
    observed state, sequence checks, heartbeat renewal and terminal release
    retain identical semantics.
    """
    if lease.last_sequence is not None and sequence <= lease.last_sequence:
        raise PlaybackConflictError("Playback event sequence is stale")
    lease.last_sequence = sequence
    lease.updated_at = now
    if event == "heartbeat":
        # Heartbeats renew liveness only; they do not invent observed
        # playback state or move the last reported position.
        lease.expires_at = now + ttl_seconds
    elif event == "seeked":
        # Seeking changes position but preserves the previous
        # playing/paused observed state (or the initial opening state).
        lease.position_ms = position_ms
    else:
        lease.position_ms = position_ms
        lease.state = event
    if event in TERMINAL_EVENTS:
        lease.active = False


def _lease_binding(lease: _PlaybackLease) -> PlaybackSessionBinding:
    return PlaybackSessionBinding(
        session_id=lease.session_id,
        generation=lease.generation,
        offer=lease.offer,
        offer_id=lease.offer_id,
        grant_id=lease.grant_id,
        offer_binding=lease.offer_binding,
        owner_id=lease.owner_id,
        encoder_id=lease.encoder_id,
        destination_id=lease.destination_id,
    )


def _lease_snapshot(lease: _PlaybackLease) -> PlaybackObservedState:
    return PlaybackObservedState(
        session_id=lease.session_id,
        offer_id=lease.offer_id,
        owner_id=lease.owner_id,
        encoder_id=lease.encoder_id,
        destination_id=lease.destination_id,
        state=lease.state,
        generation=lease.generation,
        sequence=lease.last_sequence if lease.last_sequence is not None else 0,
        position_ms=lease.position_ms,
        active=lease.active,
        expired=lease.expired,
    )


class PlaybackOwnerRegistry:
    """In-memory lease/session state for one controller process."""

    def __init__(
        self,
        *,
        ttl_seconds: float = LEASE_TTL_SECONDS,
        max_sessions: int = MAX_SESSIONS,
        clock: Callable[[], float] | None = None,
    ) -> None:
        ttl = _validate_registry_options(ttl_seconds, max_sessions, clock)
        self.ttl_seconds = ttl
        self.max_sessions = max_sessions
        # Keep the clock injectable for deterministic tests.  When left as
        # None, time.monotonic is resolved dynamically so monkeypatching the
        # module clock remains effective.
        self.clock = clock
        self._sessions: dict[str, _PlaybackLease] = {}
        self._active_by_owner: dict[tuple[str, str, str], str] = {}
        self._generation = 0
        self._lock = threading.RLock()

    def _now(self) -> float:
        return _registry_now(self.clock)

    def _refresh_locked(self, lease: _PlaybackLease, now: float) -> None:
        if _expire_lease(lease, now) and self._active_by_owner.get(lease.owner_key) == lease.session_id:
            self._active_by_owner.pop(lease.owner_key, None)

    def _expire_all_locked(self, now: float) -> None:
        for lease in self._sessions.values():
            self._refresh_locked(lease, now)

    def _ensure_capacity_locked(self, now: float) -> None:
        self._expire_all_locked(now)
        if len(self._sessions) < self.max_sessions:
            return
        inactive = sorted(
            (lease for lease in self._sessions.values() if not lease.active),
            key=lambda lease: (lease.updated_at, lease.created_at, lease.session_id),
        )
        for lease in inactive:
            self._sessions.pop(lease.session_id, None)
            if len(self._sessions) < self.max_sessions:
                return
        raise PlaybackUnavailableError("Playback session capacity is exhausted")

    def _new_opaque_id(self) -> str:
        while True:
            candidate = secrets.token_urlsafe(24)
            if candidate not in self._sessions:
                return candidate

    def open_session(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        offer_id: str,
        owner_id: str,
        encoder_id: str,
        destination_id: str,
        offer: Any = None,
        grant_id: str | None = None,
        offer_binding: Any = None,
    ) -> OpenedPlaybackSession:
        scope = validate_identifier(principal_scope, "principal_scope")
        user = validate_identifier(principal_user_id, "principal_user_id")
        offer_id = validate_identifier(offer_id, "offer_id")
        owner = validate_identifier(owner_id, "owner_id")
        encoder = validate_identifier(encoder_id, "encoder_id")
        destination = validate_identifier(destination_id, "destination_id")
        if grant_id is not None and (
            type(grant_id) is not str or not grant_id or len(grant_id) > MAX_IDENTIFIER_LENGTH
        ):
            raise PlaybackValidationError("grant identity is invalid")
        binding = _offer_binding(offer_id, offer, offer_binding)

        with self._lock:
            now = self._now()
            self._expire_all_locked(now)
            owner_key = (scope, user, owner)
            active_id = self._active_by_owner.get(owner_key)
            if active_id is not None:
                active = self._sessions.get(active_id)
                if (
                    active is not None and active.active
                    and not active.expired and active.expires_at > now
                ):
                    # Reissuing a second lease for the same live writer would
                    # invalidate the first token; require an explicit release.
                    raise PlaybackConflictError("Playback owner already has an active writer")
                self._active_by_owner.pop(owner_key, None)

            self._ensure_capacity_locked(now)
            # A replacement writer fences every earlier session for this exact
            # viewer+owner so stale reads/callbacks cannot observe it as live.
            for old_lease in self._sessions.values():
                if old_lease.owner_key == owner_key:
                    old_lease.active = False
                    old_lease.invalidated = True
            generation = self._generation + 1
            session_id = self._new_opaque_id()
            lease_token = secrets.token_urlsafe(32)
            lease = _PlaybackLease(
                session_id=session_id,
                generation=generation,
                token_digest=_token_digest(lease_token),
                principal_scope=scope,
                principal_user_id=user,
                owner_key=owner_key,
                offer_id=offer_id,
                offer=offer,
                offer_binding=binding,
                grant_id=grant_id,
                owner_id=owner,
                encoder_id=encoder,
                destination_id=destination,
                state=INITIAL_STATE,
                last_sequence=None,
                position_ms=0,
                active=True,
                expired=False,
                invalidated=False,
                created_at=now,
                updated_at=now,
                expires_at=now + self.ttl_seconds,
            )
            self._sessions[session_id] = lease
            self._active_by_owner[owner_key] = session_id
            self._generation = generation
            return OpenedPlaybackSession(
                session_id=session_id, generation=generation, lease_token=lease_token,
            )

    @staticmethod
    def _binding(lease: _PlaybackLease) -> PlaybackSessionBinding:
        return _lease_binding(lease)

    def lookup_binding(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
    ) -> PlaybackSessionBinding:
        scope = validate_identifier(principal_scope, "principal_scope")
        user = validate_identifier(principal_user_id, "principal_user_id")
        sid = validate_identifier(session_id, "session_id")
        with self._lock:
            lease = self._sessions.get(sid)
            if (
                lease is None
                or lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                raise PlaybackNotFoundError()
            return self._binding(lease)

    def active_owner_binding(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        owner_id: str,
    ) -> PlaybackSessionBinding | None:
        """Return the exact live writer binding for one viewer+owner, if any."""
        scope = validate_identifier(principal_scope, "principal_scope")
        user = validate_identifier(principal_user_id, "principal_user_id")
        owner = validate_identifier(owner_id, "owner_id")
        owner_key = (scope, user, owner)
        with self._lock:
            now = self._now()
            active_id = self._active_by_owner.get(owner_key)
            if active_id is None:
                return None
            lease = self._sessions.get(active_id)
            if lease is None:
                self._active_by_owner.pop(owner_key, None)
                return None
            self._refresh_locked(lease, now)
            if not lease.active or lease.expired:
                if self._active_by_owner.get(owner_key) == active_id:
                    self._active_by_owner.pop(owner_key, None)
                return None
            return self._binding(lease)

    def invalidate_session(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
        generation: int | None = None,
        lease_token: str | None = None,
    ) -> bool:
        """Conditionally stop one exact session without touching a replacement.

        This is used only for definitive grant denial/replacement.  Callers
        should supply whatever credentials they have so a stale callback can
        never invalidate a different session.  Releasing the owner slot is
        also conditional on the slot still pointing at this exact session id.
        """
        scope = validate_identifier(principal_scope, "principal_scope")
        user = validate_identifier(principal_user_id, "principal_user_id")
        sid = validate_identifier(session_id, "session_id")
        if generation is not None:
            generation = validate_generation(generation)
        token = validate_lease_token(lease_token) if lease_token is not None else None
        with self._lock:
            now = self._now()
            lease = self._sessions.get(sid)
            if (
                lease is None
                or lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                return False
            if generation is not None and lease.generation != generation:
                return False
            if token is not None:
                supplied_digest = _token_digest(token)
                if not hmac.compare_digest(supplied_digest, lease.token_digest):
                    return False
            self._refresh_locked(lease, now)
            lease.active = False
            lease.invalidated = True
            if self._active_by_owner.get(lease.owner_key) == lease.session_id:
                self._active_by_owner.pop(lease.owner_key, None)
            return True

    def record_event(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
        generation: int,
        lease_token: str,
        sequence: int,
        event: str,
        position_ms: int,
    ) -> PlaybackObservedState:
        scope = validate_identifier(principal_scope, "principal_scope")
        user = validate_identifier(principal_user_id, "principal_user_id")
        sid = validate_identifier(session_id, "session_id")
        generation = validate_generation(generation)
        token = validate_lease_token(lease_token)
        sequence = validate_sequence(sequence)
        event = validate_event(event)
        position_ms = validate_position_ms(position_ms)

        with self._lock:
            now = self._now()
            lease = self._sessions.get(sid)
            if (
                lease is None
                or lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                raise PlaybackNotFoundError()
            if not _verify_lease_token(lease, token):
                raise PlaybackForbiddenError("Playback lease is invalid")
            if generation != lease.generation:
                raise PlaybackConflictError("Playback session generation is stale")
            self._refresh_locked(lease, now)
            if lease.expired:
                raise PlaybackConflictError("Playback lease has expired")
            if not lease.active:
                raise PlaybackConflictError("Playback session is no longer active")
            _apply_playback_event(
                lease,
                event=event,
                sequence=sequence,
                position_ms=position_ms,
                now=now,
                ttl_seconds=self.ttl_seconds,
            )
            if event in TERMINAL_EVENTS and self._active_by_owner.get(lease.owner_key) == lease.session_id:
                self._active_by_owner.pop(lease.owner_key, None)
            return self._snapshot(lease)

    def read_session(
        self,
        *,
        principal_scope: str,
        principal_user_id: str,
        session_id: str,
    ) -> PlaybackObservedState:
        scope = validate_identifier(principal_scope, "principal_scope")
        user = validate_identifier(principal_user_id, "principal_user_id")
        sid = validate_identifier(session_id, "session_id")
        with self._lock:
            now = self._now()
            lease = self._sessions.get(sid)
            if (
                lease is None
                or lease.principal_scope != scope
                or lease.principal_user_id != user
            ):
                raise PlaybackNotFoundError()
            self._refresh_locked(lease, now)
            if lease.expired:
                raise PlaybackConflictError("Playback session has expired")
            if lease.invalidated:
                raise PlaybackConflictError("Playback session is no longer active")
            return self._snapshot(lease)

    @staticmethod
    def _snapshot(lease: _PlaybackLease) -> PlaybackObservedState:
        return _lease_snapshot(lease)


# Convenience alias for callers that refer to session registry semantics.
PlaybackSessionRegistry = PlaybackOwnerRegistry

__all__ = [
    "LEASE_TTL_SECONDS",
    "MAX_SESSIONS",
    "PLAYBACK_EVENTS",
    "TERMINAL_EVENTS",
    "PlaybackError",
    "PlaybackValidationError",
    "PlaybackNotFoundError",
    "PlaybackForbiddenError",
    "PlaybackConflictError",
    "PlaybackUnavailableError",
    "OpenedPlaybackSession",
    "PlaybackObservedState",
    "PlaybackSessionBinding",
    "PlaybackOwnerRegistry",
    "PlaybackSessionRegistry",
    "validate_identifier",
    "validate_lease_token",
    "validate_generation",
    "validate_sequence",
    "validate_position_ms",
    "validate_event",
]
