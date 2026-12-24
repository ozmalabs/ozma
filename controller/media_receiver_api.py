# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Remote receiver HTTP router for one server-configured Kodi device.

The router is opt-in.  A host includes it only when
``OZMA_MEDIA_KODI_DEVICE_ID`` is configured.  Device identity, Kodi target,
receiver content origin, encoder/destination binding, and the generated
content ticket are all server-owned; request bodies cannot override them.

Routes
------
``GET /api/v1/media/receiver``
    Requires ``read`` through the injected playback context.  Returns::

        {"device_id": "<configured device id>", "target": "<canonical target>"}

``POST /api/v1/media/receiver/play``
    Requires ``write``.  Body: ``{"offer_id": "<offer id>"}``.  Authorizes the
    exact offer in the media index, constructs a fresh
    :class:`KodiReceiverOwner` with the injected registry, issues a short-lived
    content ticket server-side, starts playback, and returns a playback
    snapshot.  The lease token and content ticket never appear in responses.

``POST /api/v1/media/receiver/control``
    Body::

        {"session_id": "...", "generation": 1, "action": "pause"}
        {"session_id": "...", "generation": 1, "action": "seek",
         "position_seconds": 30}

    ``action`` is one of ``pause``, ``resume``, ``seek``, ``stop``,
    ``observe`` or ``heartbeat``.  ``position_seconds`` is only accepted for
    ``seek``.  Every control action requires ``write`` because this is a POST
    mutation surface and the controller auth middleware classifies it as
    write-scoped.  A client may reconnect to the same controller process using
    only ``session_id`` and ``generation``; the adapter retains its lease token
    privately and effects remain serialized per owner.

Successful play and control responses are the snapshot shape::

    {
      "session_id": str,
      "generation": int,
      "owner_id": "receiver:<device_id>",
      "device_id": str,
      "offer_id": str,
      "encoder_id": str,
      "destination_id": str,
      "state": str,
      "active": bool,
      "feedback_available": bool,
      "confirmed": bool,
      "player_id": int | null,
      "media_type": str | null,
      "provider_item_id": str | null,
      "position_ms": int | null,
      "speed": int | float | null
    }

Errors raised by this router use
``{"detail": {"code": "<stable code>", "message": "<secret-free message>"}}``.
"""

from __future__ import annotations

from collections import OrderedDict
from dataclasses import dataclass
import hashlib
import ipaddress
import os
from typing import Any, Callable
from urllib.parse import quote, urlsplit

from fastapi import APIRouter, HTTPException, Request, Response

if __package__:
    from .media_playback import (
        MAX_POSITION_MS,
        PlaybackError,
        validate_generation,
        validate_identifier,
    )
    from .media_receiver_owner import (
        RECEIVER_OWNER_PREFIX,
        KodiReceiverOwner,
        ReceiverOwnerConfig,
        ReceiverOwnerError,
        ReceiverPlaybackHandle,
        ReceiverPlaybackSnapshot,
    )
else:
    from media_playback import (
        MAX_POSITION_MS,
        PlaybackError,
        validate_generation,
        validate_identifier,
    )
    from media_receiver_owner import (
        RECEIVER_OWNER_PREFIX,
        KodiReceiverOwner,
        ReceiverOwnerConfig,
        ReceiverOwnerError,
        ReceiverPlaybackHandle,
        ReceiverPlaybackSnapshot,
    )

RECEIVER_INFO_PATH = "/api/v1/media/receiver"
RECEIVER_PLAY_PATH = "/api/v1/media/receiver/play"
RECEIVER_CONTROL_PATH = "/api/v1/media/receiver/control"

CONTROL_ACTIONS = frozenset({
    "pause", "resume", "seek", "stop", "observe", "heartbeat",
})
MAX_RETAINED_SESSIONS = 256

_PlaybackContext = Callable[[Request, str], tuple[Any, str, str]]
_RouterForUser = Callable[[Request, str], Any]
_IssueTicket = Callable[..., str]


@dataclass(frozen=True)
class _RemoteBinding:
    """Validated remote configuration captured when a session was opened.

    An old handle may only be controlled while the current server remote
    configuration has the same Kodi RPC URL, content origin, target, and
    credential fingerprint.
    """

    kodi_url: str
    content_origin: str
    target: str
    credential_digest: bytes


@dataclass(frozen=True)
class _ReceiverSession:
    """Process-local link from a capability-free handle to its live adapter."""

    adapter: KodiReceiverOwner
    principal_scope: str
    principal_user_id: str
    offer_id: str
    remote: _RemoteBinding


class _ReceiverSessionStore:
    """Small bounded in-process map keyed by opaque session id.

    Nothing here stores or returns a lease token.  The adapter instance keeps
    its own token private so a same-process reconnect can resume a session
    using only the snapshotted ``session_id`` and ``generation``.
    """

    def __init__(self) -> None:
        self._sessions: OrderedDict[str, _ReceiverSession] = OrderedDict()

    def register(
        self,
        snapshot: ReceiverPlaybackSnapshot,
        adapter: KodiReceiverOwner,
        *,
        principal_scope: str,
        principal_user_id: str,
        offer_id: str,
        remote: _RemoteBinding,
    ) -> None:
        session_id = snapshot.session_id
        self._sessions.pop(session_id, None)
        self._sessions[session_id] = _ReceiverSession(
            adapter=adapter,
            principal_scope=principal_scope,
            principal_user_id=principal_user_id,
            offer_id=offer_id,
            remote=remote,
        )
        while len(self._sessions) > MAX_RETAINED_SESSIONS:
            self._sessions.popitem(last=False)

    def lookup(self, session_id: str) -> _ReceiverSession | None:
        return self._sessions.get(session_id)


def _error_detail(code: str, message: str) -> dict[str, str]:
    return {"code": code, "message": message}


def _raise_owner_error(exc: ReceiverOwnerError) -> None:
    raise HTTPException(
        status_code=exc.status_code,
        detail=_error_detail(exc.code, exc.message),
    ) from None


def _raise_config_error(
    message: str = "Receiver playback is not configured safely",
) -> None:
    raise HTTPException(
        status_code=503,
        detail=_error_detail("media_receiver_unavailable", message),
    ) from None


def _raise_validation_error(message: str) -> None:
    raise HTTPException(
        status_code=422,
        detail=_error_detail("media_receiver_invalid", message),
    ) from None


def _raise_stale_error(message: str = "Playback owner session is stale") -> None:
    raise HTTPException(
        status_code=409,
        detail=_error_detail("media_receiver_stale_control", message),
    ) from None


def _configured_device_id() -> str:
    raw = os.environ.get("OZMA_MEDIA_KODI_DEVICE_ID", "").strip()
    if not raw:
        raise ValueError("OZMA_MEDIA_KODI_DEVICE_ID is required")
    try:
        validate_identifier(raw, "device_id")
        validate_identifier(f"{RECEIVER_OWNER_PREFIX}{raw}", "owner_id")
    except PlaybackError as exc:
        raise ValueError("OZMA_MEDIA_KODI_DEVICE_ID is invalid") from exc
    return raw


def _configured_identifiers(device_id: str) -> tuple[str, str]:
    encoder_id = os.environ.get("OZMA_MEDIA_KODI_ENCODER_ID", "").strip() or "direct"
    destination_id = (
        os.environ.get("OZMA_MEDIA_KODI_DESTINATION_ID", "").strip()
        or f"kodi:{device_id}"
    )
    return encoder_id, destination_id


def _resolve_target(media_router: Any) -> str:
    explicit = os.environ.get("OZMA_MEDIA_KODI_TARGET", "").strip()
    if not explicit:
        explicit = os.environ.get("OZMA_MEDIA_TARGET_DEFAULT", "").strip()
    if explicit:
        target = explicit
    else:
        config = getattr(media_router, "config", None)
        default = getattr(config, "default_target", "")
        target = default.strip() if isinstance(default, str) and default.strip() else "lounge"
    try:
        supported, canonical = media_router.resolve_target(target)
    except Exception:
        _raise_config_error("Receiver target configuration is unavailable")
    if not supported or canonical != target:
        _raise_config_error("Receiver target must be an exact canonical Kodi destination")
    return target


def _validate_remote_url(
    value: Any, *,
    allow_path: bool,
    unsafe_http_message: str,
) -> str:
    """Validate one server-controlled remote URL without echoing it.

    Both the Kodi JSON-RPC endpoint (which receives Basic credentials) and the
    receiver content origin (which carries the short-lived content ticket)
    must be HTTPS, except that explicit loopback HTTP is allowed.
    """
    if (
        type(value) is not str
        or not value
        or value != value.strip()
        or any(
            ord(char) < 32 or ord(char) == 127 or char.isspace()
            for char in value
        )
        or "\\" in value
    ):
        _raise_config_error("Receiver remote URL is not configured safely")
    try:
        parsed = urlsplit(value)
        host = parsed.hostname
        _ = parsed.port
    except ValueError:
        _raise_config_error("Receiver remote URL is not configured safely")
    if (
        parsed.scheme not in {"http", "https"}
        or not parsed.netloc
        or not host
        or parsed.username is not None
        or parsed.password is not None
        or parsed.query
        or parsed.fragment
        or (not allow_path and parsed.path not in {"", "/"})
    ):
        _raise_config_error("Receiver remote URL is not configured safely")
    if parsed.scheme == "http":
        loopback = host.casefold() == "localhost"
        if not loopback:
            try:
                loopback = ipaddress.ip_address(host).is_loopback
            except ValueError:
                loopback = False
        if not loopback:
            _raise_config_error(unsafe_http_message)
    return value.rstrip("/")


def _remote_binding(media_router: Any) -> _RemoteBinding:
    """Validate and capture the exact remote configuration for a session."""
    config = getattr(media_router, "config", None)
    if config is None:
        _raise_config_error("Receiver remote configuration is unavailable")
    kodi_url = _validate_remote_url(
        getattr(config, "kodi_url", None),
        allow_path=True,
        unsafe_http_message=(
            "Kodi RPC URL must use HTTPS except for loopback connections"
        ),
    )
    content_origin = _validate_remote_url(
        getattr(config, "receiver_content_origin", None),
        allow_path=False,
        unsafe_http_message=(
            "Receiver content origin must use HTTPS except for loopback ticket transport"
        ),
    )
    target = _resolve_target(media_router)
    kodi_user = getattr(config, "kodi_user", "")
    kodi_password = getattr(config, "kodi_password", "")
    if type(kodi_user) is not str or type(kodi_password) is not str:
        _raise_config_error("Kodi receiver credentials are not configured safely")
    credential_digest = hashlib.sha256(
        kodi_user.encode("utf-8") + b"\0" + kodi_password.encode("utf-8"),
    ).digest()
    return _RemoteBinding(
        kodi_url=kodi_url,
        content_origin=content_origin,
        target=target,
        credential_digest=credential_digest,
    )


def _content_url(origin: str, offer_id: str) -> str:
    return (
        f"{origin}/api/v1/media/offers/{quote(offer_id, safe='')}/content"
    )


def _authorize_offer(
    index: Any, principal_scope: str, offer_id: str,
) -> tuple[Any, Any]:
    authorize = getattr(index, "authorize_delivery_offer", None)
    if not callable(authorize):
        _raise_config_error("Media receiver authorization is unavailable")
    try:
        authorized = authorize(principal_scope, offer_id)
    except HTTPException:
        raise
    except Exception:
        _raise_config_error("Media receiver authorization is unavailable")
    if authorized is None:
        raise HTTPException(
            status_code=404,
            detail=_error_detail("media_offer_unavailable", "Ready media offer is unavailable"),
        ) from None
    try:
        offer, grant = authorized
    except (TypeError, ValueError):
        _raise_config_error("Media receiver authorization is unavailable")
    if (
        getattr(offer, "offer_id", None) != offer_id
        or getattr(offer, "principal_scope", None) != principal_scope
        or getattr(grant, "offer_id", offer_id) != offer_id
        or getattr(grant, "principal_scope", principal_scope) != principal_scope
    ):
        raise HTTPException(
            status_code=404,
            detail=_error_detail("media_offer_unavailable", "Ready media offer is unavailable"),
        ) from None
    grant_id = getattr(grant, "grant_id", None)
    if type(grant_id) is not str or not grant_id or len(grant_id) > 256:
        _raise_config_error("Media receiver authorization is unavailable")
    source_revision = getattr(offer, "source_revision", None)
    if type(source_revision) is not str or not source_revision or len(source_revision) > 1024:
        _raise_config_error("Media receiver authorization is unavailable")
    active_check = getattr(index, "offer_grant_is_active", None)
    if not callable(active_check):
        _raise_config_error("Media receiver authorization is unavailable")
    try:
        active = active_check(
            principal_scope,
            offer_id,
            grant_id,
            expected_offer=offer,
        )
    except HTTPException:
        raise
    except Exception:
        _raise_config_error("Media receiver authorization is unavailable")
    if not active:
        raise HTTPException(
            status_code=403,
            detail=_error_detail(
                "media_receiver_denied",
                "Playback grant is no longer active",
            ),
        ) from None
    return offer, grant


def build_receiver_router(
    app: Any,
    playback_context: _PlaybackContext,
    router_for_user: _RouterForUser,
    issue_ticket: _IssueTicket,
) -> APIRouter:
    """Build the authenticated receiver router bound to one server device."""
    device_id = _configured_device_id()
    encoder_id, destination_id = _configured_identifiers(device_id)
    sessions = _ReceiverSessionStore()

    def _registry() -> Any:
        registry = getattr(getattr(app, "state", None), "media_playback", None)
        if registry is None:
            _raise_config_error("Playback owner sessions are not configured")
        return registry

    def _no_store(response: Response) -> None:
        response.headers["Cache-Control"] = "no-store"

    def _snapshot_response(
        snapshot: ReceiverPlaybackSnapshot, response: Response,
    ) -> dict[str, Any]:
        _no_store(response)
        return snapshot.to_dict()

    def _settle_existing_owner(
        *,
        index: Any,
        registry: Any,
        principal_scope: str,
        principal_user_id: str,
        owner_id: str,
    ) -> None:
        """Refuse a valid live owner or release a definitively dead binding.

        This runs before ticket issuance and adapter construction, so a
        second play request for the same configured receiver cannot acquire a
        ticket or disturb another offer's active shared-registry lease.
        """
        try:
            active = registry.active_owner_binding(
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                owner_id=owner_id,
            )
        except Exception:
            _raise_config_error("Playback owner registry is unavailable")
        if active is None:
            return
        active_offer_id = getattr(active, "offer_id", None)
        authorized_active = False
        if type(active_offer_id) is str and active_offer_id:
            authorize = getattr(index, "authorize_delivery_offer", None)
            checker = getattr(index, "offer_grant_is_active", None)
            if callable(authorize) and callable(checker):
                try:
                    result = authorize(principal_scope, active_offer_id)
                except Exception:
                    _raise_config_error("Media receiver authorization is unavailable")
                if result is not None:
                    try:
                        active_offer, active_grant = result
                    except (TypeError, ValueError):
                        _raise_config_error("Media receiver authorization is unavailable")
                    active_grant_id = getattr(active_grant, "grant_id", None)
                    bound_offer = getattr(active, "offer", None)
                    if bound_offer is not None:
                        offer_matches = active_offer == bound_offer
                    else:
                        offer_matches = True
                        for field, value in getattr(active, "offer_binding", ()) or ():
                            if not hasattr(active_offer, field) or getattr(active_offer, field) != value:
                                offer_matches = False
                                break
                    if (
                        getattr(active_offer, "offer_id", None) == active_offer_id
                        and getattr(active_offer, "principal_scope", None) == principal_scope
                        and getattr(active_grant, "offer_id", None) == active_offer_id
                        and getattr(active_grant, "principal_scope", None) == principal_scope
                        and type(active_grant_id) is str and active_grant_id
                        and (
                            getattr(active, "grant_id", None) is None
                            or active_grant_id == active.grant_id
                        )
                        and offer_matches
                    ):
                        try:
                            authorized_active = bool(checker(
                                principal_scope,
                                active_offer_id,
                                active_grant_id,
                                expected_offer=active_offer,
                            ))
                        except Exception:
                            _raise_config_error("Media receiver authorization is unavailable")
        if authorized_active:
            raise HTTPException(
                status_code=409,
                detail=_error_detail(
                    "media_receiver_conflict",
                    "Receiver playback already has an exclusive owner",
                ),
            ) from None
        try:
            registry.invalidate_session(
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                session_id=active.session_id,
                generation=active.generation,
            )
        except Exception:
            _raise_config_error("Playback owner registry is unavailable")

    router = APIRouter()

    @router.get(RECEIVER_INFO_PATH)
    async def receiver_info(request: Request, response: Response) -> dict[str, str]:
        playback_context(request, "read")
        media_router = router_for_user(request, "read")
        target = _resolve_target(media_router)
        _no_store(response)
        return {"device_id": device_id, "target": target}

    @router.post(RECEIVER_PLAY_PATH)
    async def receiver_play(
        request: Request, body: dict[str, Any], response: Response,
    ) -> dict[str, Any]:
        index, principal_scope, principal_user_id = playback_context(request, "write")
        media_router = router_for_user(request, "write")
        if type(body) is not dict or set(body) != {"offer_id"}:
            _raise_validation_error("Receiver play requires only offer_id")
        try:
            offer_id = validate_identifier(body["offer_id"], "offer_id")
        except PlaybackError as exc:
            _raise_validation_error(exc.message)
        offer, grant = _authorize_offer(index, principal_scope, offer_id)
        remote = _remote_binding(media_router)
        registry = _registry()
        _settle_existing_owner(
            index=index,
            registry=registry,
            principal_scope=principal_scope,
            principal_user_id=principal_user_id,
            owner_id=f"{RECEIVER_OWNER_PREFIX}{device_id}",
        )
        try:
            config = ReceiverOwnerConfig(
                device_id=device_id,
                offer_id=offer_id,
                encoder_id=encoder_id,
                destination_id=destination_id,
                target=remote.target,
            )
            adapter = KodiReceiverOwner(
                router=media_router,
                registry=registry,
                index=index,
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                config=config,
            )
        except ValueError:
            _raise_config_error("Receiver playback binding is invalid")
        try:
            ticket = issue_ticket(
                principal_user_id=principal_user_id,
                principal_scope=principal_scope,
                offer_id=offer.offer_id,
                grant_id=grant.grant_id,
                source_revision=offer.source_revision,
            )
        except HTTPException:
            raise
        except Exception:
            _raise_config_error("Receiver ticket signing is unavailable")
        if type(ticket) is not str or not ticket:
            _raise_config_error("Receiver ticket signing is unavailable")
        try:
            snapshot = await adapter.play(
                content_url=_content_url(remote.content_origin, offer_id),
                ticket=ticket,
            )
        except ReceiverOwnerError as exc:
            _raise_owner_error(exc)
        except HTTPException:
            raise
        except Exception:
            _raise_config_error("Receiver playback could not be completed")
        sessions.register(
            snapshot,
            adapter,
            principal_scope=principal_scope,
            principal_user_id=principal_user_id,
            offer_id=offer_id,
            remote=remote,
        )
        return _snapshot_response(snapshot, response)

    @router.post(RECEIVER_CONTROL_PATH)
    async def receiver_control(
        request: Request, body: dict[str, Any], response: Response,
    ) -> dict[str, Any]:
        _index, principal_scope, principal_user_id = playback_context(request, "write")
        if type(body) is not dict:
            _raise_validation_error("Receiver control body is invalid")
        action = body.get("action")
        if not isinstance(action, str) or action not in CONTROL_ACTIONS:
            _raise_validation_error("Receiver control action is unsupported")
        if set(body) - {"session_id", "generation", "action", "position_seconds"}:
            _raise_validation_error("Receiver control has unsupported fields")
        if "session_id" not in body or "generation" not in body:
            _raise_validation_error("Receiver control requires session_id and generation")
        try:
            session_id = validate_identifier(body["session_id"], "session_id")
            generation = validate_generation(body["generation"])
        except PlaybackError as exc:
            _raise_validation_error(exc.message)
        position_seconds: int | None = None
        if action == "seek":
            if "position_seconds" not in body:
                _raise_validation_error("seek requires a non-negative whole-number position_seconds")
            raw_position = body["position_seconds"]
            if (
                isinstance(raw_position, bool)
                or not isinstance(raw_position, int)
                or raw_position < 0
                or raw_position > MAX_POSITION_MS // 1000
            ):
                _raise_validation_error(
                    "seek requires a non-negative whole-number position_seconds",
                )
            position_seconds = raw_position
        elif "position_seconds" in body:
            _raise_validation_error("position_seconds is only valid for seek")
        media_router = router_for_user(request, "write")
        current_remote = _remote_binding(media_router)
        session = sessions.lookup(session_id)
        if session is None:
            _raise_stale_error()
        if (
            session.principal_scope != principal_scope
            or session.principal_user_id != principal_user_id
            or session.offer_id != session.adapter.config.offer_id
        ):
            # Do not reveal whether another viewer/offer has this session id.
            raise HTTPException(
                status_code=404,
                detail=_error_detail("media_receiver_session_unavailable", "Playback owner session is unavailable"),
            ) from None
        if current_remote != session.remote:
            _raise_stale_error(
                "Receiver remote configuration changed; start a new playback session",
            )
        adapter_remote = _remote_binding(session.adapter.router)
        if adapter_remote != session.remote:
            _raise_stale_error(
                "Receiver remote configuration changed; start a new playback session",
            )
        handle = ReceiverPlaybackHandle(session_id=session_id, generation=generation)
        try:
            if action == "observe":
                snapshot = await session.adapter.observe(handle)
            elif action == "heartbeat":
                snapshot = await session.adapter.heartbeat(handle)
            else:
                snapshot = await session.adapter.control(
                    handle, action, position_seconds=position_seconds,
                )
        except ReceiverOwnerError as exc:
            _raise_owner_error(exc)
        except HTTPException:
            raise
        except Exception:
            _raise_config_error("Receiver control could not be completed")
        return _snapshot_response(snapshot, response)

    return router


__all__ = [
    "RECEIVER_INFO_PATH",
    "RECEIVER_PLAY_PATH",
    "RECEIVER_CONTROL_PATH",
    "CONTROL_ACTIONS",
    "build_receiver_router",
]
