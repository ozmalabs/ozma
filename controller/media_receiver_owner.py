# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Remote Kodi playback owner adapter.

This module binds the existing :class:`~controller.media_router.MediaRouter`
granted-content playback and control operations to one server-configured
Kodi receiver, one exact delivery offer, and one exact destination.  It does
not expose a route, take an owner, target, or offer from the caller, issue
Kodi effects itself, or grant access to media bytes.

The adapter layers four things around ``MediaRouter``:

* an injected :class:`~controller.media_playback.PlaybackOwnerRegistry` lease
  with a stable server-side owner identity (``receiver:<device_id>``);
* revalidation of the exact offer and active grant in the real media index
  before starting and before every control/observation operation;
* independent Kodi player identity, position, and speed readback, including
  reconciliation of ambiguous effect replies without resending the effect;
* secret-free results and errors.  The viewer content cookie/ticket is only
  handed to ``MediaRouter.play_granted_content`` and is never retained in
  observations, snapshots, exceptions, or logs.

Feedback is deliberately separate from the lease.  Losing or withdrawing
Kodi observation feedback does not release the exclusive owner, does not
confirm a transport state, and makes a stop confirmable only from independent
active-player readback (an empty active video set when no bound identity is
known).
"""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
from typing import Any, Callable
from urllib.parse import quote, urlsplit

if __package__:
    from .media_playback import (
        MAX_POSITION_MS,
        PlaybackConflictError,
        PlaybackError,
        PlaybackForbiddenError,
        PlaybackNotFoundError,
        PlaybackOwnerRegistry,
        PlaybackValidationError,
        validate_identifier,
    )
    from .media_router import (
        KodiCommandOutcomeUnknown,
        KodiRpcError,
        MediaRouterError,
    )
else:
    from media_playback import (
        MAX_POSITION_MS,
        PlaybackConflictError,
        PlaybackError,
        PlaybackForbiddenError,
        PlaybackNotFoundError,
        PlaybackOwnerRegistry,
        PlaybackValidationError,
        validate_identifier,
    )
    from media_router import (
        KodiCommandOutcomeUnknown,
        KodiRpcError,
        MediaRouterError,
    )

RECEIVER_OWNER_PREFIX = "receiver:"
DEFAULT_OBSERVATION_TIMEOUT = 2.0
DEFAULT_POLL_INTERVAL = 0.1


class ReceiverOwnerError(Exception):
    """Public, secret-free receiver owner error with an HTTP status hint."""

    def __init__(
        self,
        message: str,
        *,
        status_code: int = 400,
        code: str = "media_receiver_error",
    ) -> None:
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.code = code


class ReceiverOwnerValidationError(ReceiverOwnerError):
    def __init__(self, message: str) -> None:
        super().__init__(
            message, status_code=422, code="media_receiver_invalid",
        )


class ReceiverOwnerDeniedError(ReceiverOwnerError):
    def __init__(self, message: str = "Media playback authorization is no longer active") -> None:
        super().__init__(
            message, status_code=403, code="media_receiver_denied",
        )


class ReceiverOwnerConflictError(ReceiverOwnerError):
    def __init__(self, message: str = "Receiver playback already has an exclusive owner") -> None:
        super().__init__(
            message, status_code=409, code="media_receiver_conflict",
        )


class ReceiverOwnerStaleError(ReceiverOwnerError):
    def __init__(self, message: str = "Playback owner session is stale") -> None:
        super().__init__(
            message, status_code=409, code="media_receiver_stale_control",
        )


class ReceiverOwnerUnavailableError(ReceiverOwnerError):
    def __init__(self, message: str = "Kodi receiver is unavailable") -> None:
        super().__init__(
            message, status_code=503, code="media_receiver_unavailable",
        )


class ReceiverOwnerRejectedError(ReceiverOwnerError):
    def __init__(self, message: str = "Kodi receiver rejected the playback request") -> None:
        super().__init__(
            message, status_code=502, code="media_receiver_rejected",
        )


class ReceiverOwnerOutcomeUnknownError(ReceiverOwnerError):
    def __init__(self, message: str = "Kodi playback outcome is unknown") -> None:
        super().__init__(
            message, status_code=504, code="media_receiver_outcome_unknown",
        )


class _DefinitiveAuthorizationDenied(Exception):
    """Internal signal that invalidates one exact bound lease."""


@dataclass(frozen=True)
class ReceiverOwnerConfig:
    """Server-owned receiver identity and exact offer/destination binding.

    ``target`` must be the canonical Kodi destination label accepted by
    ``MediaRouter.resolve_target``.  In particular, aliases that resolve to a
    different canonical destination are rejected rather than silently
    retargeted.
    """

    device_id: str
    offer_id: str
    encoder_id: str
    destination_id: str
    target: str

    def __post_init__(self) -> None:
        for name, value in (
            ("device_id", self.device_id),
            ("offer_id", self.offer_id),
            ("encoder_id", self.encoder_id),
            ("destination_id", self.destination_id),
        ):
            if (
                type(value) is not str
                or not value
                or not value.strip()
                or len(value) > 256
                or _has_forbidden_characters(value)
            ):
                raise ValueError(f"{name} is invalid")
        if len(RECEIVER_OWNER_PREFIX) + len(self.device_id) > 256:
            raise ValueError("device_id is too long for a receiver owner identity")
        if (
            type(self.target) is not str
            or not self.target
            or not self.target.strip()
            or len(self.target) > 128
            or _has_forbidden_characters(self.target)
        ):
            raise ValueError("target is invalid")


@dataclass(frozen=True)
class ReceiverPlaybackHandle:
    """Capability-free handle for one lease generation of this adapter."""

    session_id: str
    generation: int


@dataclass(frozen=True)
class ReceiverPlaybackSnapshot:
    """Observed receiver state; never contains a lease token or media cookie."""

    session_id: str
    generation: int
    owner_id: str
    device_id: str
    offer_id: str
    encoder_id: str
    destination_id: str
    state: str
    active: bool
    feedback_available: bool
    confirmed: bool
    player_id: int | None
    media_type: str | None
    provider_item_id: str | None
    position_ms: int | None
    speed: int | float | None

    @property
    def handle(self) -> ReceiverPlaybackHandle:
        return ReceiverPlaybackHandle(self.session_id, self.generation)

    def to_dict(self) -> dict[str, Any]:
        return {
            "session_id": self.session_id,
            "generation": self.generation,
            "owner_id": self.owner_id,
            "device_id": self.device_id,
            "offer_id": self.offer_id,
            "encoder_id": self.encoder_id,
            "destination_id": self.destination_id,
            "state": self.state,
            "active": self.active,
            "feedback_available": self.feedback_available,
            "confirmed": self.confirmed,
            "player_id": self.player_id,
            "media_type": self.media_type,
            "provider_item_id": self.provider_item_id,
            "position_ms": self.position_ms,
            "speed": self.speed,
        }


@dataclass(frozen=True)
class _ObservedPlayer:
    player_id: int
    position_seconds: float
    speed: int | float
    media_type: str
    provider_item_id: str | None


@dataclass
class _BoundPlayback:
    handle: ReceiverPlaybackHandle
    lease_token: str
    offer: Any
    grant_id: str
    expected_content_url: str
    expected_endpoint: tuple[str, str, str]
    state: str = "opening"
    active: bool = True
    feedback_available: bool = False
    confirmed: bool = False
    invalidated: bool = False
    player_id: int | None = None
    media_type: str | None = None
    provider_item_id: str | None = None
    position_ms: int | None = None
    speed: int | float | None = None
    sequence: int = 0


def _has_forbidden_characters(value: str) -> bool:
    for char in value:
        codepoint = ord(char)
        if codepoint < 32 or codepoint == 127:
            return True
        if 0xD800 <= codepoint <= 0xDFFF:
            return True
    return False


def _is_number(value: Any) -> bool:
    return not isinstance(value, bool) and isinstance(value, (int, float))


def _seconds_from_kodi_time(value: Any) -> float | None:
    if not isinstance(value, dict):
        return None
    parts = [value.get("hours", 0), value.get("minutes", 0), value.get("seconds", 0)]
    if any(not _is_number(part) for part in parts):
        return None
    milliseconds = value.get("milliseconds", 0)
    if not _is_number(milliseconds):
        return None
    seconds = (
        float(parts[0]) * 3600 + float(parts[1]) * 60
        + float(parts[2]) + float(milliseconds) / 1000
    )
    if seconds < 0:
        return None
    return seconds


def _position_ms(seconds: float) -> int:
    milliseconds = int(round(max(0.0, seconds) * 1000))
    return max(0, min(milliseconds, MAX_POSITION_MS))


def _endpoint_from_kodi_file(value: Any) -> tuple[str, str, str] | None:
    """Extract only scheme/netloc/path, dropping any ``|Cookie=...`` suffix."""
    if type(value) is not str or not value:
        return None
    raw = value.split("|", 1)[0]
    parsed = urlsplit(raw)
    if not parsed.scheme or not parsed.netloc:
        return None
    return (parsed.scheme, parsed.netloc, parsed.path)


class KodiReceiverOwner:
    """One server-bound remote Kodi playback owner over an injected registry."""

    def __init__(
        self,
        *,
        router: Any,
        registry: PlaybackOwnerRegistry,
        index: Any,
        principal_scope: str,
        principal_user_id: str,
        config: ReceiverOwnerConfig,
        observation_timeout: float = DEFAULT_OBSERVATION_TIMEOUT,
        poll_interval: float = DEFAULT_POLL_INTERVAL,
    ) -> None:
        if router is None or not all(
            callable(getattr(router, name, None))
            for name in ("play_granted_content", "control", "_kodi", "resolve_target")
        ):
            raise ValueError("A MediaRouter-compatible router is required")
        if registry is None:
            raise ValueError("A PlaybackOwnerRegistry is required")
        for name in (
            "open_session", "active_owner_binding", "invalidate_session",
            "record_event",
        ):
            if not callable(getattr(registry, name, None)):
                raise ValueError("A PlaybackOwnerRegistry is required")
        if index is None or not callable(
            getattr(index, "authorize_delivery_offer", None)
        ):
            raise ValueError("A media index with delivery authorization is required")
        if not callable(getattr(index, "offer_grant_is_active", None)):
            raise ValueError("A media index with active grant checks is required")
        if not isinstance(config, ReceiverOwnerConfig):
            raise ValueError("A ReceiverOwnerConfig is required")
        try:
            scope = validate_identifier(principal_scope, "principal_scope")
            user = validate_identifier(principal_user_id, "principal_user_id")
        except PlaybackError as exc:
            raise ValueError(exc.message) from None
        owner_id = f"{RECEIVER_OWNER_PREFIX}{config.device_id}"
        try:
            validate_identifier(owner_id, "owner_id")
        except PlaybackError as exc:
            raise ValueError(exc.message) from None
        supported, canonical_target = router.resolve_target(config.target)
        if not supported or canonical_target != config.target:
            raise ValueError("Receiver target must be an exact canonical Kodi destination")
        if (
            isinstance(observation_timeout, bool)
            or not _is_number(observation_timeout)
            or float(observation_timeout) <= 0
        ):
            raise ValueError("observation_timeout must be positive")
        if (
            isinstance(poll_interval, bool)
            or not _is_number(poll_interval)
            or float(poll_interval) <= 0
        ):
            raise ValueError("poll_interval must be positive")
        self.router = router
        self.registry = registry
        self.index = index
        self.principal_scope = scope
        self.principal_user_id = user
        self.config = config
        self.owner_id = owner_id
        self.observation_timeout = float(observation_timeout)
        self.poll_interval = float(poll_interval)
        self._lock = asyncio.Lock()
        self._active: _BoundPlayback | None = None

    # ── Public API ────────────────────────────────────────────────────────

    async def play(self, *, content_url: str, ticket: str) -> ReceiverPlaybackSnapshot:
        """Authorize, acquire the exclusive lease, open, and observe playback."""
        async with self._lock:
            if not getattr(getattr(self.router, "config", None), "kodi_enabled", False):
                raise ReceiverOwnerUnavailableError("Kodi receiver is not configured")
            expected_url, expected_endpoint = self._validate_content_target(
                content_url, ticket,
            )
            try:
                offer, grant_id = self._authorize_offer()
            except _DefinitiveAuthorizationDenied:
                raise ReceiverOwnerDeniedError(
                    "Playback media offer is unavailable or no longer granted",
                ) from None
            opened, lease_token, bound_offer, bound_grant = self._open_exclusive_lease(
                offer, grant_id,
            )
            bound = _BoundPlayback(
                handle=ReceiverPlaybackHandle(opened.session_id, opened.generation),
                lease_token=lease_token,
                offer=bound_offer,
                grant_id=bound_grant,
                expected_content_url=expected_url,
                expected_endpoint=expected_endpoint,
            )
            # Replacing a previous local binding never reuses an old handle;
            # old handles fail the session/generation match.
            self._active = bound
            try:
                effect_result = await self.router.play_granted_content(
                    expected_url,
                    ticket,
                    self.config.offer_id,
                    target=self.config.target,
                )
            except KodiCommandOutcomeUnknown:
                return await self._confirm_play_after_ambiguous_effect(bound)
            except MediaRouterError:
                self._invalidate_bound(bound)
                raise ReceiverOwnerRejectedError(
                    "Kodi receiver rejected the granted playback",
                ) from None
            except Exception:
                # An unexpected transport failure after dispatch is ambiguous;
                # reconcile observation instead of replaying Player.Open.
                return await self._confirm_play_after_ambiguous_effect(bound)
            if isinstance(effect_result, dict) and effect_result.get("ok") is False:
                self._invalidate_bound(bound)
                raise ReceiverOwnerRejectedError(
                    "Kodi receiver rejected the granted playback",
                ) from None
            return await self._confirm_play_observation(bound)

    async def start(self, *, content_url: str, ticket: str) -> ReceiverPlaybackSnapshot:
        return await self.play(content_url=content_url, ticket=ticket)

    async def control(
        self,
        handle: ReceiverPlaybackHandle,
        action: str,
        *,
        position_seconds: int | None = None,
    ) -> ReceiverPlaybackSnapshot:
        if action not in {"pause", "resume", "seek", "stop"}:
            raise ReceiverOwnerValidationError("Kodi control action is unsupported")
        if action == "seek":
            if (
                isinstance(position_seconds, bool)
                or not isinstance(position_seconds, int)
                or position_seconds < 0
            ):
                raise ReceiverOwnerValidationError(
                    "Seek position must be a non-negative whole number of seconds",
                )
        elif position_seconds is not None:
            raise ReceiverOwnerValidationError(
                "Seek position is only valid for the seek action",
            )
        async with self._lock:
            bound, binding = self._require_current(handle)
            self._revalidate_bound_grant(bound, binding)
            if action == "stop":
                return await self._stop_locked(bound)
            return await self._control_locked(bound, action, position_seconds)

    async def pause(self, handle: ReceiverPlaybackHandle) -> ReceiverPlaybackSnapshot:
        return await self.control(handle, "pause")

    async def resume(self, handle: ReceiverPlaybackHandle) -> ReceiverPlaybackSnapshot:
        return await self.control(handle, "resume")

    async def seek(
        self, handle: ReceiverPlaybackHandle, position_seconds: int,
    ) -> ReceiverPlaybackSnapshot:
        return await self.control(handle, "seek", position_seconds=position_seconds)

    async def stop(self, handle: ReceiverPlaybackHandle) -> ReceiverPlaybackSnapshot:
        return await self.control(handle, "stop")

    async def observe(self, handle: ReceiverPlaybackHandle) -> ReceiverPlaybackSnapshot:
        """Read Kodi identity/position/speed independently of any command reply."""
        async with self._lock:
            bound, binding = self._require_current(handle)
            self._revalidate_bound_grant(bound, binding)
            previous_state = bound.state
            observed = await self._read_kodi_observation(bound)
            if observed is None:
                self._withdraw_feedback(bound)
                return self._snapshot(bound)
            self._apply_observation(bound, observed)
            if bound.state != previous_state and bound.state in {"playing", "paused"}:
                self._record_event(
                    bound,
                    bound.state,
                    bound.position_ms if bound.position_ms is not None else 0,
                )
            return self._snapshot(bound)

    async def heartbeat(self, handle: ReceiverPlaybackHandle) -> ReceiverPlaybackSnapshot:
        """Renew the lease liveness without inventing observed transport state."""
        async with self._lock:
            bound, binding = self._require_current(handle)
            self._revalidate_bound_grant(bound, binding)
            position_ms = bound.position_ms if bound.position_ms is not None else 0
            self._record_event(bound, "heartbeat", position_ms)
            return self._snapshot(bound)

    def withdraw_feedback(
        self, handle: ReceiverPlaybackHandle,
    ) -> ReceiverPlaybackSnapshot:
        """Drop observed identity/position/speed confirmation without releasing."""
        bound = self._active
        if (
            bound is None
            or not bound.active
            or bound.invalidated
            or handle.session_id != bound.handle.session_id
            or handle.generation != bound.handle.generation
        ):
            raise ReceiverOwnerStaleError()
        self._withdraw_feedback(bound)
        return self._snapshot(bound)

    def invalidate(
        self, handle: ReceiverPlaybackHandle | None = None,
    ) -> bool:
        """Invalidate the exact current lease without sending a Kodi effect."""
        bound = self._active
        if bound is None or not bound.active or bound.invalidated:
            return False
        if handle is not None and (
            handle.session_id != bound.handle.session_id
            or handle.generation != bound.handle.generation
        ):
            raise ReceiverOwnerStaleError()
        self._invalidate_bound(bound)
        return True

    # ── Lease and grant authority ─────────────────────────────────────────

    def _open_exclusive_lease(
        self, offer: Any, grant_id: str,
    ) -> tuple[Any, str, Any, str]:
        opened = None
        bound_offer = offer
        bound_grant = grant_id
        for _attempt in range(3):
            try:
                opened = self.registry.open_session(
                    principal_scope=self.principal_scope,
                    principal_user_id=self.principal_user_id,
                    offer_id=self.config.offer_id,
                    owner_id=self.owner_id,
                    encoder_id=self.config.encoder_id,
                    destination_id=self.config.destination_id,
                    offer=offer,
                    grant_id=grant_id,
                )
                break
            except PlaybackConflictError:
                try:
                    active = self.registry.active_owner_binding(
                        principal_scope=self.principal_scope,
                        principal_user_id=self.principal_user_id,
                        owner_id=self.owner_id,
                    )
                except Exception:
                    raise ReceiverOwnerUnavailableError(
                        "Playback owner registry is unavailable",
                    ) from None
                if active is None:
                    continue
                try:
                    bound_offer, bound_grant = self._authorize_offer(
                        expected_offer=getattr(active, "offer", None),
                        expected_grant_id=getattr(active, "grant_id", None),
                        binding=active,
                    )
                except _DefinitiveAuthorizationDenied:
                    try:
                        self.registry.invalidate_session(
                            principal_scope=self.principal_scope,
                            principal_user_id=self.principal_user_id,
                            session_id=active.session_id,
                            generation=active.generation,
                        )
                    except Exception:
                        pass
                    continue
                raise ReceiverOwnerConflictError() from None
            except PlaybackValidationError:
                raise ReceiverOwnerValidationError(
                    "Receiver playback binding is invalid",
                ) from None
            except PlaybackError:
                raise ReceiverOwnerUnavailableError(
                    "Playback owner registry is unavailable",
                ) from None
            except Exception:
                raise ReceiverOwnerUnavailableError(
                    "Playback owner registry is unavailable",
                ) from None
        if opened is None:
            raise ReceiverOwnerConflictError()
        # The opened lease token is the only credential needed for events.  It
        # stays in the private binding; public snapshots carry no token.
        try:
            token = self._opened_lease_token(opened)
        except Exception:
            try:
                self.registry.invalidate_session(
                    principal_scope=self.principal_scope,
                    principal_user_id=self.principal_user_id,
                    session_id=opened.session_id,
                    generation=opened.generation,
                )
            except Exception:
                pass
            raise ReceiverOwnerUnavailableError(
                "Playback owner registry returned an invalid lease",
            ) from None
        return opened, token, bound_offer, bound_grant

    def _opened_lease_token(self, opened: Any) -> str:
        token = getattr(opened, "lease_token", None)
        if (
            type(getattr(opened, "session_id", None)) is not str
            or type(getattr(opened, "generation", None)) is not int
            or type(token) is not str
            or not token
        ):
            raise ValueError("invalid opened lease")
        return token

    @staticmethod
    def _offer_matches_binding(
        offer: Any, reference_offer: Any, binding: Any,
    ) -> bool:
        """Exact offer equality, falling back to serialized binding fields."""
        if (
            type(offer) is type(reference_offer)
            and hasattr(offer, "__dataclass_fields__")
        ):
            return offer == reference_offer
        if offer == reference_offer:
            return True
        for field, value in getattr(binding, "offer_binding", ()) or ():
            if not hasattr(offer, field) or getattr(offer, field) != value:
                return False
        return binding is not None

    def _authorize_offer(
        self,
        *,
        expected_offer: Any = None,
        expected_grant_id: str | None = None,
        binding: Any = None,
    ) -> tuple[Any, str]:
        try:
            authorized = self.index.authorize_delivery_offer(
                self.principal_scope, self.config.offer_id,
            )
        except Exception:
            raise ReceiverOwnerUnavailableError(
                "Media playback authorization is unavailable",
            ) from None
        if authorized is None:
            raise _DefinitiveAuthorizationDenied()
        try:
            offer, grant = authorized
        except (TypeError, ValueError):
            raise ReceiverOwnerUnavailableError(
                "Media playback authorization is unavailable",
            ) from None
        if (
            getattr(offer, "offer_id", None) != self.config.offer_id
            or getattr(offer, "principal_scope", None) != self.principal_scope
        ):
            raise _DefinitiveAuthorizationDenied()
        grant_id = getattr(grant, "grant_id", None)
        if type(grant_id) is not str or not grant_id or len(grant_id) > 256:
            raise ReceiverOwnerUnavailableError(
                "Media playback authorization is unavailable",
            )
        if (
            getattr(grant, "offer_id", self.config.offer_id) != self.config.offer_id
            or getattr(grant, "principal_scope", self.principal_scope)
            != self.principal_scope
        ):
            raise _DefinitiveAuthorizationDenied()
        if expected_grant_id is not None and grant_id != expected_grant_id:
            raise _DefinitiveAuthorizationDenied()
        if binding is not None:
            if getattr(binding, "offer_id", None) != self.config.offer_id:
                raise _DefinitiveAuthorizationDenied()
            if (
                getattr(binding, "grant_id", None) is not None
                and grant_id != binding.grant_id
            ):
                raise _DefinitiveAuthorizationDenied()
        reference_offer = (
            expected_offer
            if expected_offer is not None
            else (getattr(binding, "offer", None) if binding is not None else None)
        )
        if reference_offer is not None and not self._offer_matches_binding(
            offer, reference_offer, binding,
        ):
            raise _DefinitiveAuthorizationDenied()
        checker = getattr(self.index, "offer_grant_is_active", None)
        if not callable(checker):
            raise ReceiverOwnerUnavailableError(
                "Media playback authorization is unavailable",
            )
        expected_for_check = reference_offer if reference_offer is not None else offer
        try:
            active = checker(
                self.principal_scope,
                self.config.offer_id,
                grant_id,
                expected_offer=expected_for_check,
            )
        except Exception:
            raise ReceiverOwnerUnavailableError(
                "Media playback authorization is unavailable",
            ) from None
        if not active:
            raise _DefinitiveAuthorizationDenied()
        return offer, grant_id

    def _revalidate_bound_grant(self, bound: _BoundPlayback, binding: Any) -> None:
        try:
            self._authorize_offer(
                expected_offer=bound.offer,
                expected_grant_id=bound.grant_id,
                binding=binding,
            )
        except _DefinitiveAuthorizationDenied:
            self._invalidate_bound(bound)
            raise ReceiverOwnerDeniedError(
                "Playback grant is no longer active",
            ) from None

    def _require_current(
        self, handle: ReceiverPlaybackHandle,
    ) -> tuple[_BoundPlayback, Any]:
        if not isinstance(handle, ReceiverPlaybackHandle):
            raise ReceiverOwnerValidationError("Playback owner handle is invalid")
        bound = self._active
        if (
            bound is None
            or handle.session_id != bound.handle.session_id
            or handle.generation != bound.handle.generation
        ):
            raise ReceiverOwnerStaleError()
        if bound.invalidated or not bound.active:
            raise ReceiverOwnerStaleError("Playback owner session is no longer active")
        try:
            binding = self.registry.active_owner_binding(
                principal_scope=self.principal_scope,
                principal_user_id=self.principal_user_id,
                owner_id=self.owner_id,
            )
        except PlaybackValidationError:
            raise ReceiverOwnerValidationError(
                "Playback owner binding is invalid",
            ) from None
        except Exception:
            raise ReceiverOwnerUnavailableError(
                "Playback owner registry is unavailable",
            ) from None
        if binding is None:
            self._mark_stale(bound)
            raise ReceiverOwnerStaleError("Playback owner lease is no longer active")
        if (
            binding.session_id != bound.handle.session_id
            or binding.generation != bound.handle.generation
            or binding.offer_id != self.config.offer_id
            or binding.encoder_id != self.config.encoder_id
            or binding.destination_id != self.config.destination_id
            or binding.owner_id != self.owner_id
        ):
            self._mark_stale(bound)
            raise ReceiverOwnerStaleError("Playback owner lease binding is stale")
        return bound, binding

    # ── Independent Kodi observation ──────────────────────────────────────

    def _validate_content_target(
        self, content_url: Any, ticket: Any,
    ) -> tuple[str, tuple[str, str, str]]:
        if type(ticket) is not str or not ticket:
            raise ReceiverOwnerValidationError("Receiver content ticket is invalid")
        if type(content_url) is not str or not content_url:
            raise ReceiverOwnerValidationError("Receiver content target is invalid")
        origin = getattr(getattr(self.router, "config", None), "receiver_content_origin", "")
        parsed_origin = urlsplit(origin)
        parsed_content = urlsplit(content_url)
        expected_path = (
            f"/api/v1/media/offers/{quote(self.config.offer_id, safe='')}/content"
        )
        if (
            not origin or parsed_origin.scheme not in {"http", "https"}
            or not parsed_origin.netloc or parsed_origin.username or parsed_origin.password
            or parsed_origin.path not in {"", "/"} or parsed_origin.query
            or parsed_origin.fragment
            or parsed_content.scheme != parsed_origin.scheme
            or parsed_content.netloc != parsed_origin.netloc
            or parsed_content.path != expected_path
            or parsed_content.query or parsed_content.fragment
            or parsed_content.username or parsed_content.password
        ):
            raise ReceiverOwnerValidationError("Receiver content target is invalid")
        return content_url, (
            parsed_content.scheme, parsed_content.netloc, expected_path,
        )

    @staticmethod
    def _active_video_ids(players: Any) -> list[int] | None:
        """Normalize a GetActivePlayers result into video player ids.

        ``MediaRouter._kodi`` turns an empty list result into ``{}`` because it
        reads falsy results as an empty object, so ``{}`` means zero players.
        Any other malformed shape returns ``None`` (unknown, not empty).
        """
        if isinstance(players, dict) and not players:
            return []
        if not isinstance(players, list):
            return None
        video_ids: list[int] = []
        for player in players:
            if not isinstance(player, dict):
                return None
            if player.get("type") != "video":
                continue
            player_id = player.get("playerid")
            if isinstance(player_id, bool) or not isinstance(player_id, int):
                return None
            video_ids.append(player_id)
        return video_ids

    async def _read_kodi_observation(
        self, bound: _BoundPlayback,
    ) -> _ObservedPlayer | None:
        try:
            players = await self.router._kodi("Player.GetActivePlayers")
        except MediaRouterError:
            return None
        if self._active_video_ids(players) is None:
            return None
        if not isinstance(players, list):
            return None
        matches: list[_ObservedPlayer] = []
        for player in players:
            if not isinstance(player, dict) or player.get("type") != "video":
                continue
            player_id = player.get("playerid")
            if isinstance(player_id, bool) or not isinstance(player_id, int):
                continue
            try:
                item_result = await self.router._kodi(
                    "Player.GetItem",
                    {
                        "playerid": player_id,
                        "properties": ["file", "title", "type"],
                    },
                )
            except MediaRouterError:
                continue
            item = item_result.get("item") if isinstance(item_result, dict) else None
            if not isinstance(item, dict):
                continue
            if _endpoint_from_kodi_file(item.get("file")) != bound.expected_endpoint:
                continue
            try:
                properties = await self.router._kodi(
                    "Player.GetProperties",
                    {
                        "playerid": player_id,
                        "properties": ["time", "totaltime", "speed"],
                    },
                )
            except MediaRouterError:
                continue
            if not isinstance(properties, dict):
                continue
            position = _seconds_from_kodi_time(properties.get("time"))
            speed = properties.get("speed")
            if position is None or not _is_number(speed):
                continue
            item_type = item.get("type")
            media_type = (
                item_type if item_type in {"movie", "episode"} else "granted_offer"
            )
            raw_item_id = item.get("id")
            provider_item_id = (
                str(raw_item_id)
                if raw_item_id is not None and str(raw_item_id) != ""
                else None
            )
            matches.append(
                _ObservedPlayer(
                    player_id=player_id,
                    position_seconds=position,
                    speed=speed,
                    media_type=media_type,
                    provider_item_id=provider_item_id,
                )
            )
        if len(matches) != 1:
            return None
        return matches[0]

    async def _poll_observation(
        self,
        bound: _BoundPlayback,
        predicate: Callable[[_ObservedPlayer], bool] | None,
    ) -> tuple[_ObservedPlayer | None, bool]:
        loop = asyncio.get_running_loop()
        deadline = loop.time() + self.observation_timeout
        last: _ObservedPlayer | None = None
        while True:
            observed = await self._read_kodi_observation(bound)
            if observed is None:
                last = None
            else:
                last = observed
                if predicate is None or predicate(observed):
                    return observed, True
            now = loop.time()
            if now >= deadline:
                return last, False
            await asyncio.sleep(min(self.poll_interval, max(0.0, deadline - now)))

    async def _confirm_stopped(self, bound: _BoundPlayback) -> bool:
        loop = asyncio.get_running_loop()
        deadline = loop.time() + self.observation_timeout
        while True:
            confirmed = False
            try:
                players = await self.router._kodi("Player.GetActivePlayers")
            except MediaRouterError:
                self._withdraw_feedback(bound)
                players = None
            video_ids = self._active_video_ids(players)
            if video_ids is not None:
                if bound.feedback_available and bound.player_id is not None:
                    # The bound identity is gone, even if another video
                    # player exists.  Never stop or report that other one.
                    confirmed = bound.player_id not in video_ids
                else:
                    # With feedback withdrawn there is no trusted identity,
                    # so stop is confirmed only by an empty video set.
                    confirmed = not video_ids
            if confirmed:
                return True
            now = loop.time()
            if now >= deadline:
                return False
            await asyncio.sleep(min(self.poll_interval, max(0.0, deadline - now)))

    def _apply_observation(self, bound: _BoundPlayback, observed: _ObservedPlayer) -> None:
        bound.player_id = observed.player_id
        bound.media_type = observed.media_type
        bound.provider_item_id = observed.provider_item_id
        bound.position_ms = _position_ms(observed.position_seconds)
        bound.speed = observed.speed
        bound.state = "paused" if observed.speed == 0 else "playing"
        bound.feedback_available = True
        bound.confirmed = True

    @staticmethod
    def _withdraw_feedback(bound: _BoundPlayback) -> None:
        bound.feedback_available = False
        bound.confirmed = False
        bound.player_id = None
        bound.media_type = None
        bound.provider_item_id = None
        bound.position_ms = None
        bound.speed = None
        bound.state = "unknown"

    def _mark_stale(self, bound: _BoundPlayback) -> None:
        bound.invalidated = True
        bound.active = False
        self._withdraw_feedback(bound)

    def _invalidate_bound(self, bound: _BoundPlayback) -> None:
        try:
            self.registry.invalidate_session(
                principal_scope=self.principal_scope,
                principal_user_id=self.principal_user_id,
                session_id=bound.handle.session_id,
                generation=bound.handle.generation,
                lease_token=bound.lease_token,
            )
        except Exception:
            pass
        self._mark_stale(bound)

    def _record_event(
        self, bound: _BoundPlayback, event: str, position_ms: int,
    ) -> None:
        next_sequence = bound.sequence + 1
        safe_position = max(0, min(int(position_ms), MAX_POSITION_MS))
        try:
            self.registry.record_event(
                principal_scope=self.principal_scope,
                principal_user_id=self.principal_user_id,
                session_id=bound.handle.session_id,
                generation=bound.handle.generation,
                lease_token=bound.lease_token,
                sequence=next_sequence,
                event=event,
                position_ms=safe_position,
            )
        except (PlaybackConflictError, PlaybackNotFoundError, PlaybackForbiddenError):
            self._mark_stale(bound)
            raise ReceiverOwnerStaleError() from None
        except PlaybackValidationError:
            raise ReceiverOwnerValidationError(
                "Playback observation is invalid",
            ) from None
        except PlaybackError:
            raise ReceiverOwnerUnavailableError(
                "Playback owner registry is unavailable",
            ) from None
        except Exception:
            raise ReceiverOwnerUnavailableError(
                "Playback owner registry is unavailable",
            ) from None
        bound.sequence = next_sequence

    # ── Effects, reconciliation, and snapshots ────────────────────────────

    async def _confirm_play_after_ambiguous_effect(
        self, bound: _BoundPlayback,
    ) -> ReceiverPlaybackSnapshot:
        # Player.Open is never reissued; only independent observation decides.
        observed, matched = await self._poll_observation(bound, None)
        if observed is None or not matched:
            self._withdraw_feedback(bound)
            raise ReceiverOwnerOutcomeUnknownError(
                "Kodi may have started playback; independent confirmation is required",
            ) from None
        self._apply_observation(bound, observed)
        self._record_event(
            bound,
            "paused" if bound.state == "paused" else "playing",
            bound.position_ms if bound.position_ms is not None else 0,
        )
        return self._snapshot(bound)

    async def _confirm_play_observation(
        self, bound: _BoundPlayback,
    ) -> ReceiverPlaybackSnapshot:
        observed, matched = await self._poll_observation(bound, None)
        if observed is None or not matched:
            self._withdraw_feedback(bound)
            raise ReceiverOwnerOutcomeUnknownError(
                "Kodi did not provide independent playback feedback",
            ) from None
        self._apply_observation(bound, observed)
        self._record_event(
            bound,
            "paused" if bound.state == "paused" else "playing",
            bound.position_ms if bound.position_ms is not None else 0,
        )
        return self._snapshot(bound)

    @staticmethod
    def _action_predicate(
        action: str, position_seconds: int | None,
    ) -> Callable[[_ObservedPlayer], bool]:
        if action == "pause":
            return lambda observed: observed.speed == 0
        if action == "resume":
            return lambda observed: observed.speed > 0
        assert position_seconds is not None
        return lambda observed: abs(observed.position_seconds - position_seconds) <= 2.0

    async def _confirm_control_observation(
        self,
        bound: _BoundPlayback,
        action: str,
        position_seconds: int | None,
        *,
        ambiguous: bool,
    ) -> ReceiverPlaybackSnapshot:
        observed, matched = await self._poll_observation(
            bound, self._action_predicate(action, position_seconds),
        )
        if observed is not None:
            self._apply_observation(bound, observed)
        else:
            self._withdraw_feedback(bound)
        if not matched:
            if ambiguous:
                raise ReceiverOwnerOutcomeUnknownError(
                    "Kodi may have applied the control; independent confirmation is required",
                ) from None
            raise ReceiverOwnerOutcomeUnknownError(
                "Kodi did not independently confirm the control",
            ) from None
        event = {"pause": "paused", "resume": "playing", "seek": "seeked"}[action]
        assert observed is not None
        self._record_event(
            bound,
            event,
            _position_ms(observed.position_seconds),
        )
        return self._snapshot(bound)

    async def _control_locked(
        self,
        bound: _BoundPlayback,
        action: str,
        position_seconds: int | None,
    ) -> ReceiverPlaybackSnapshot:
        try:
            result = await self.router.control(
                action,
                target=self.config.target,
                position_seconds=position_seconds,
                offer_id=self.config.offer_id,
                expected_content_url=bound.expected_content_url,
            )
        except KodiCommandOutcomeUnknown:
            # Never send the effectful command twice.  Reconcile actual state.
            return await self._confirm_control_observation(
                bound, action, position_seconds, ambiguous=True,
            )
        except KodiRpcError:
            raise ReceiverOwnerRejectedError(
                "Kodi receiver rejected the playback control",
            ) from None
        except MediaRouterError as exc:
            if "does not match the granted offer" in str(exc):
                self._withdraw_feedback(bound)
                raise ReceiverOwnerStaleError(
                    "Active Kodi video no longer matches the bound offer",
                ) from None
            if "exceeds the active item's duration" in str(exc):
                raise ReceiverOwnerValidationError(
                    "Seek position exceeds the active item's duration",
                ) from None
            if "control action is unsupported" in str(exc):
                raise ReceiverOwnerValidationError(
                    "Kodi control action is unsupported",
                ) from None
            self._withdraw_feedback(bound)
            raise ReceiverOwnerUnavailableError(
                "Kodi receiver control is unavailable",
            ) from None
        except Exception:
            self._withdraw_feedback(bound)
            raise ReceiverOwnerUnavailableError(
                "Kodi receiver control is unavailable",
            ) from None
        if not isinstance(result, dict) or result.get("ok") is not True:
            status = result.get("status") if isinstance(result, dict) else None
            if status == "no_active_video":
                self._withdraw_feedback(bound)
                raise ReceiverOwnerStaleError(
                    "Bound Kodi video is no longer active",
                ) from None
            if status == "ambiguous_active_video":
                self._withdraw_feedback(bound)
                raise ReceiverOwnerConflictError(
                    "Kodi has ambiguous active video players",
                ) from None
            if status == "unsupported_target":
                raise ReceiverOwnerConflictError(
                    "Configured receiver target is not supported",
                ) from None
            self._withdraw_feedback(bound)
            raise ReceiverOwnerOutcomeUnknownError(
                "Kodi control did not confirm the requested action",
            ) from None
        return await self._confirm_control_observation(
            bound, action, position_seconds, ambiguous=False,
        )

    async def _stop_locked(self, bound: _BoundPlayback) -> ReceiverPlaybackSnapshot:
        try:
            result = await self.router.control(
                "stop",
                target=self.config.target,
                position_seconds=None,
                offer_id=self.config.offer_id,
                expected_content_url=bound.expected_content_url,
            )
        except KodiCommandOutcomeUnknown:
            if await self._confirm_stopped(bound):
                return self._finish_stopped(bound)
            self._withdraw_feedback(bound)
            raise ReceiverOwnerOutcomeUnknownError(
                "Kodi may have stopped playback; independent stop confirmation is required",
            ) from None
        except KodiRpcError:
            raise ReceiverOwnerRejectedError(
                "Kodi receiver rejected the playback control",
            ) from None
        except MediaRouterError as exc:
            if "does not match the granted offer" in str(exc):
                self._withdraw_feedback(bound)
                raise ReceiverOwnerStaleError(
                    "Active Kodi video no longer matches the bound offer",
                ) from None
            if "control action is unsupported" in str(exc):
                raise ReceiverOwnerValidationError(
                    "Kodi control action is unsupported",
                ) from None
            self._withdraw_feedback(bound)
            raise ReceiverOwnerUnavailableError(
                "Kodi receiver control is unavailable",
            ) from None
        except Exception:
            self._withdraw_feedback(bound)
            raise ReceiverOwnerUnavailableError(
                "Kodi receiver control is unavailable",
            ) from None
        if not isinstance(result, dict) or result.get("ok") is not True:
            status = result.get("status") if isinstance(result, dict) else None
            if status == "no_active_video":
                if await self._confirm_stopped(bound):
                    return self._finish_stopped(bound)
                self._withdraw_feedback(bound)
                raise ReceiverOwnerOutcomeUnknownError(
                    "Kodi stop could not be confirmed independently",
                ) from None
            if status == "ambiguous_active_video":
                self._withdraw_feedback(bound)
                raise ReceiverOwnerConflictError(
                    "Kodi has ambiguous active video players",
                ) from None
            if status == "unsupported_target":
                raise ReceiverOwnerConflictError(
                    "Configured receiver target is not supported",
                ) from None
            self._withdraw_feedback(bound)
            raise ReceiverOwnerOutcomeUnknownError(
                "Kodi stop did not confirm",
            ) from None
        if not await self._confirm_stopped(bound):
            self._withdraw_feedback(bound)
            raise ReceiverOwnerOutcomeUnknownError(
                "Kodi stop could not be confirmed independently",
            ) from None
        return self._finish_stopped(bound)

    def _finish_stopped(self, bound: _BoundPlayback) -> ReceiverPlaybackSnapshot:
        position_ms = bound.position_ms if bound.position_ms is not None else 0
        try:
            self._record_event(bound, "ended", position_ms)
        except ReceiverOwnerStaleError:
            # The stop effect is already confirmed by Kodi readback; a lease
            # lost concurrently must not turn that into a false failure.
            pass
        bound.state = "stopped"
        bound.active = False
        bound.invalidated = True
        bound.confirmed = True
        bound.feedback_available = False
        bound.player_id = None
        bound.media_type = None
        bound.provider_item_id = None
        bound.position_ms = None
        bound.speed = None
        return self._snapshot(bound)

    def _snapshot(self, bound: _BoundPlayback) -> ReceiverPlaybackSnapshot:
        return ReceiverPlaybackSnapshot(
            session_id=bound.handle.session_id,
            generation=bound.handle.generation,
            owner_id=self.owner_id,
            device_id=self.config.device_id,
            offer_id=self.config.offer_id,
            encoder_id=self.config.encoder_id,
            destination_id=self.config.destination_id,
            state=bound.state,
            active=bound.active,
            feedback_available=bound.feedback_available,
            confirmed=bound.confirmed,
            player_id=bound.player_id,
            media_type=bound.media_type,
            provider_item_id=bound.provider_item_id,
            position_ms=bound.position_ms,
            speed=bound.speed,
        )


__all__ = [
    "RECEIVER_OWNER_PREFIX",
    "DEFAULT_OBSERVATION_TIMEOUT",
    "DEFAULT_POLL_INTERVAL",
    "ReceiverOwnerError",
    "ReceiverOwnerValidationError",
    "ReceiverOwnerDeniedError",
    "ReceiverOwnerConflictError",
    "ReceiverOwnerStaleError",
    "ReceiverOwnerUnavailableError",
    "ReceiverOwnerRejectedError",
    "ReceiverOwnerOutcomeUnknownError",
    "ReceiverOwnerConfig",
    "ReceiverPlaybackHandle",
    "ReceiverPlaybackSnapshot",
    "KodiReceiverOwner",
]
