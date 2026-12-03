# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Typed response models for the mobile-facing controller REST endpoints.

These mirror the exact dictionaries returned by the route handlers in
``api.py``.  Optional fields are only serialised when the handler included
them in the response (``response_model_exclude_unset=True`` on the route), so
adding a model never changes the wire payload.

Keep this module free of controller imports: the OpenAPI dump imports it via
``api.py`` with the controller directory on ``sys.path``.
"""

from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel


# ── Auth ────────────────────────────────────────────────────────────────────


class AuthUserResponse(BaseModel):
    """``User.to_dict()`` for the user included in a named login response."""

    id: str
    username: str
    display_name: str
    email: str
    connect_account_id: str
    role: str
    created_at: float
    last_seen: float


class ControllerTokenResponse(BaseModel):
    """Response from ``POST /api/v1/auth/token``.

    ``user`` is present only for named-user logins; the legacy password-only
    path omits it.
    """

    token: str
    expires_in: int
    scopes: list[str]
    user: AuthUserResponse | None = None


# ── Nodes ───────────────────────────────────────────────────────────────────


class NodeDisplay(BaseModel):
    """Display geometry derived from a node's ``display_outputs``."""

    index: int
    width: int
    height: int
    name: str


class NodeResponse(BaseModel):
    """``NodeInfo.to_dict()`` plus the list/detail route decorations."""

    id: str
    host: str
    port: int
    role: str
    hw: str
    fw_version: str
    proto_version: int
    capabilities: list[str]
    machine_class: str
    display_outputs: list[dict[str, Any]]
    # Monotonic timestamp, not wall-clock.  Mobile renders its own ISO value.
    last_seen: float
    mesh_transports: list[str]
    hid_active: bool
    displays: list[NodeDisplay]

    # Optional fields: ``to_dict`` omits the key rather than emitting null.
    proto_major: int | None = None
    proto_minor: int | None = None
    owner_user_id: str | None = None
    vnc_host: str | None = None
    vnc_port: int | None = None
    stream_url: str | None = None
    api_port: int | None = None
    audio_type: str | None = None
    audio_sink: str | None = None
    audio_vban_port: int | None = None
    mic_vban_port: int | None = None
    capture_device: str | None = None
    camera_streams: list[dict[str, Any]] | None = None
    frigate_host: str | None = None
    frigate_port: int | None = None
    seat_count: int | None = None
    seat_config: dict[str, Any] | None = None
    owner_id: str | None = None
    shared_with: list[str] | None = None
    share_permissions: dict[str, str] | None = None
    parent_node_id: str | None = None
    seat_id: str | None = None
    mesh_quic_port: int | None = None
    mesh_quic_fingerprint: str | None = None
    sunshine_port: int | None = None
    vm_guest_ip: str | None = None
    pci_devices: list[str] | None = None


class NodeListResponse(BaseModel):
    nodes: list[NodeResponse]
    active_node_id: str | None


# ── Scenarios ───────────────────────────────────────────────────────────────


class ScenarioTransition(BaseModel):
    style: str
    duration_ms: int


class ScenarioResponse(BaseModel):
    """``Scenario.to_dict()``; optional blocks are omitted when unused."""

    id: str
    name: str
    node_id: str | None
    color: str
    transition_in: ScenarioTransition
    motion: dict[str, Any] | None = None
    bluetooth: dict[str, Any] | None = None
    capture_source: str | None = None
    capture_sources: list[str] | None = None
    wallpaper: dict[str, Any] | None = None
    setup_profile: dict[str, Any] | None = None


class ScenarioListResponse(BaseModel):
    scenarios: list[ScenarioResponse]
    active_id: str | None


# ── Cameras ─────────────────────────────────────────────────────────────────


class PrivacyZoneResponse(BaseModel):
    x: float
    y: float
    width: float
    height: float
    mode: Literal["blur", "blackout"]


class CameraPrivacyResponse(BaseModel):
    level: Literal["disabled", "local_only", "network", "public"]
    acknowledged: bool
    acknowledged_by: str
    zones: list[PrivacyZoneResponse]
    recording_notice: bool


class CameraResponse(BaseModel):
    """``CameraSource.to_dict()``.

    ``node_id`` and ``frigate_name`` are reserved for camera-node/Frigate
    integrations: local cameras omit them, and the route keeps them absent
    from the payload until a producer supplies them.
    """

    id: str
    name: str
    type: str
    path: str
    width: int
    height: int
    fps: int
    active: bool
    tags: list[str]
    privacy: CameraPrivacyResponse
    stream_path: str | None
    mjpeg_path: str | None
    snapshot_path: str
    node_id: str | None = None
    frigate_name: str | None = None


class CameraListResponse(BaseModel):
    cameras: list[CameraResponse]
    privacy_notice: str | None = None


# ── Notifications / push ────────────────────────────────────────────────────


class NotificationRecord(BaseModel):
    id: str
    title: str
    body: str
    created_at: str
    snapshot_url: str | None
    camera_id: str | None
    node_id: str | None
    event_type: str
    read: bool


class NotificationMobileListResponse(BaseModel):
    notifications: list[NotificationRecord]
    unread_count: int
    limit: int
    offset: int


class NotificationChannelListResponse(BaseModel):
    """Legacy dashboard shape returned when ``format`` is not ``mobile``."""

    channels: list[dict[str, Any]]
    recent: list[dict[str, Any]]


NotificationListResponse = (
    NotificationMobileListResponse | NotificationChannelListResponse
)


class PushRegistration(BaseModel):
    id: str
    device_token: str
    platform: Literal["ios", "android"]
    device_name: str | None
    registered_at: str
    last_used: str | None


class PushRegisterResponse(BaseModel):
    ok: bool
    registration_id: str


class PushRegistrationListResponse(BaseModel):
    registrations: list[PushRegistration]


# ── Guest invites ───────────────────────────────────────────────────────────


class GuestInvite(BaseModel):
    """A guest invite with the server-side token removed."""

    id: str
    invite_url: str
    expires_at: str
    camera_ids: list[str]
    label: str | None
    created_by: str
    created_at: str
    accepted_at: str | None
    accepted_by_email: str | None
    revoked: bool


class GuestInviteResponse(BaseModel):
    ok: bool
    invite: GuestInvite


class GuestListResponse(BaseModel):
    invites: list[GuestInvite]


# ── WHIP / mobile camera ingest ─────────────────────────────────────────────


class MobileSessionResponse(BaseModel):
    """``MobileSession.to_dict()``; ended sessions are not retained."""

    session_id: str
    camera_id: str
    name: str
    created_at: float
    relay_rtmp_url: str
    bytes_received: int
    status: Literal["connecting", "active"]


class WhipSessionListResponse(BaseModel):
    sessions: list[MobileSessionResponse]
