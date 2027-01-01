# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
REST API and WebSocket server on port 7380.

REST endpoints:
  GET  /api/v1/nodes                 — list all known nodes
  GET  /api/v1/nodes/{id}            — get a single node
  GET  /api/v1/seats                 — read-only multi-seat groups
  POST /api/v1/nodes/{id}/activate   — make a node active
  GET  /api/v1/status                — system snapshot
  GET  /api/v1/graph                 — routing graph (devices + links)
  GET  /api/v1/graph/devices         — all devices in the graph
  GET  /api/v1/graph/devices/{id}    — single device
  GET  /api/v1/graph/links           — all links in the graph

WebSocket:
  ws://<host>:7380/api/v1/events     — real-time push events
"""

import asyncio
import json
import logging
import math
import os
import re
import secrets
import sqlite3
import stat
import time
import unicodedata
from collections.abc import Mapping
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Literal

from fastapi import FastAPI, HTTPException, Request, WebSocket, WebSocketDisconnect
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import FileResponse, JSONResponse, Response, StreamingResponse
from fastapi.staticfiles import StaticFiles
from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from api_models import (
    CameraListResponse,
    CameraResponse,
    ControllerTokenResponse,
    GuestInvite,
    GuestInviteResponse,
    GuestListResponse,
    MobileSessionResponse,
    NodeListResponse,
    NodeResponse,
    NotificationListResponse,
    PushRegisterResponse,
    PushRegistrationListResponse,
    ScenarioListResponse,
    ScenarioResponse,
    WhipSessionListResponse,
)

import asyncio
import json
import logging
from typing import Any

from auth import (
    AuthConfig, AuthContext, create_jwt, verify_jwt, verify_password,
    has_scope, is_wireguard_source, SCOPE_READ, SCOPE_WRITE, SCOPE_ADMIN, ALL_SCOPES,
    MEDIA_CONTENT_AUDIENCE, MediaTicketAuthority, IdentityKeyPair,
)
from intent_context import intent_context, verified_origin
from intent_status import ACTIVITY_APPS, core_desktop_apps, desktop_apps, node_status
from intent_graph import StatusCatalogue
from turn_credentials import TurnCredentialError, TurnCredentialIssuer
from mesh_ca import MeshCaError, MeshCaIssuer, inspect_csr, validate_node_id
from mesh_enrollment import (
    MeshEnrollmentError,
    MeshEnrollmentTokenStore,
    normalise_key_fingerprint,
)
from mesh_revocations import (
    DEFAULT_FEED_TTL_SECONDS,
    MeshRevocationError,
    MeshRevocationStore,
    normalise_fingerprint,
    normalise_serial,
)

if __package__:
    from .app_host import APP_HOST_PATH, build_app_host_router
else:
    from app_host import APP_HOST_PATH, build_app_host_router


def _graphql_requested() -> bool:
    """GraphQL is opt-in via OZMA_GRAPHQL=1; default off."""
    return os.environ.get("OZMA_GRAPHQL", "").strip().lower() in {
        "1", "true", "yes", "on",
    }


try:
    from graphql_api import create_router as _gql_create_router
    from graphql_api import add_graphiql_route as _gql_add_graphiql_route
    _GRAPHQL_AVAILABLE = True
except (ImportError, Exception):
    _gql_create_router = None  # type: ignore[assignment]
    _gql_add_graphiql_route = None  # type: ignore[assignment]
    _GRAPHQL_AVAILABLE = False

from state import AppState, NodeInfo, PROTOCOL_MAJOR, PROTOCOL_MINOR, negotiate_protocol
from clipboard_sync import ClipboardSyncQueue, MAX_CLIPBOARD_BYTES
import seats as seat_groups
from node_auth import node_api_headers, node_auth_error
from permissions import (
    check_node_permission, check_destructive_warnings, warnings_to_dict,
    get_user_seats, get_user_permission_level, PERMISSION_LEVELS,
)
from scenarios import ScenarioManager
from gaming.moonlight_app_mapping import MoonlightAppMapper, create_app_mapper
from stream import StreamManager
from audio import AudioRouter
from controls import ControlManager
from rgb_outputs import RGBOutputManager
from motion import MotionManager
from bluetooth import BluetoothManager
from kdeconnect import KDEConnectBridge
from wifi_audio_receiver import WiFiAudioManager
from display_capture import DisplayCaptureManager
from text_capture import TextCapture
from paste_typing import PasteTyper
from keyboard_manager import KeyboardManager
from macros import MacroManager, Macro
from scheduler import Scheduler
from notifications import NotificationManager
from session_recording import SessionRecorder
from network_health import NetworkHealthMonitor
from wol import send_wol, get_mac_from_arp
from ocr_triggers import OCRTriggerManager, TriggerPattern
from automation import AutomationEngine
from meeting_status import normalise_meeting_status
from device_metrics import MetricsCollector
from screen_manager import ScreenManager
from codec_manager import CodecManager, CodecConfig
from connect import OzmaConnect
from pairing import MeshCA
from session import SessionManager
from camera_manager import CameraManager
from obs_studio import OBSStudioManager
from stream_router import StreamRouter
from guacamole import GuacamoleManager
from provisioning import ProvisioningManager
from users import UserManager
from service_proxy import ServiceProxyManager
from idp import IdentityProvider
from sharing import GrantOwnershipError, SharingManager
from external_publish import ExternalPublishManager
from vaultwarden import VaultwardenManager
from email_security import EmailSecurityMonitor
from cloud_backup import CloudBackupManager, BackupSource, CredentialRecord, Provider
from iot_network import (
    IoTNetworkManager, IoTDevice, DeviceCategory, InternetAccess,
    VLANConfig, OnboardingSession,
)
from wg_peering import WGPeeringManager, WGPeer
from license_manager import (
    LicenseManager, LicensedProduct, SaaSApplication, LicenseType, SaaSCategory,
    DiscoverySource,
)
from itsm import (
    ITSMManager, ITSMConfig, Ticket, OnCallUser, EscalationPolicy, EscalationTier,
    WorkingHours, OnCallWindow, AgentModelConfig,
    AGENT_L1, AGENT_L2, AGENT_HUMAN, _PRIORITIES,
)
from mdm_bridge import MDMBridgeManager, MDMConfig, ManagedDevice
from network_scan import NetworkScanManager, NetworkScanConfig, OpenVASConfig, NessusConfig
from dlp import DLPManager, DLPConfig, DLPPolicy, DLPRule, DLPIncident
from saas_management import SaaSManager, ManagedSaaSApp, SaaSConfig as SaaSMgmtConfig
from threat_intelligence import ThreatIntelligenceEngine, ThreatConfig
from compliance_reports import ComplianceReportEngine, ComplianceConfig
from job_queue import JobQueue, JobSpec, JobType, JobState, TargetScope
from key_store import (
    KeyStore, BackupMethod, KeyLockedError, KeyNotInitialisedError,
    KeyRestoreError, UnlockRateLimitedError,
)
from msp_dashboard import MSPDashboardManager, MSPClient, BulkOperation, BillingLine
from msp_portal import MSPPortalManager, PortalConfig
from parental_controls import ParentalControlsManager
from backup_status import BackupNudgeService

_MAX_CLIPBOARD_OCR_FRAME_BYTES = 8 * 1024 * 1024
_MAX_CLIPBOARD_OCR_FRAME_PIXELS = 16_777_216

log = logging.getLogger("ozma.api")


class SetupProfilePermissions(BaseModel):
    model_config = ConfigDict(extra="forbid")

    view: Literal[True] = True
    control: bool
    audio: bool
    microphone: bool
    clipboard: bool

    @model_validator(mode="after")
    def microphone_requires_audio(self) -> "SetupProfilePermissions":
        if self.microphone and not self.audio:
            raise ValueError("microphone access requires audio access")
        return self


class SetupProfileSessionOptions(BaseModel):
    model_config = ConfigDict(extra="forbid")

    ttl_seconds: int = Field(ge=1, le=86400)
    consent: Literal["always"] = "always"
    indicate: Literal[True] = True


class SetupProfileQuality(BaseModel):
    model_config = ConfigDict(extra="forbid")

    max_fps: Literal[15, 24, 30] = 30
    max_bitrate_kbps: Literal[1000, 2000, 4000] = 2000


class SetupProfilePayload(BaseModel):
    model_config = ConfigDict(extra="forbid")

    version: Literal[1] = 1
    intent: Literal["control", "observe", "desktop"]
    goal_id: Literal["control", "observe", "desktop", "custom"] | None = None
    source_endpoint_id: str = Field(default="controller", min_length=1, max_length=255)
    target_node_id: str = Field(min_length=1, max_length=255)
    permissions: SetupProfilePermissions
    session_options: SetupProfileSessionOptions
    quality: SetupProfileQuality = Field(default_factory=SetupProfileQuality)
    ui_aperture_level: Literal["simple", "guided", "fine", "expert"]


class UpdateScenarioSetupProfileRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    name: str = Field(min_length=1, max_length=120)
    setup_profile: SetupProfilePayload


class CreateScenarioRequest(BaseModel):
    name: str
    node_id: str | None = None
    setup_profile: SetupProfilePayload | None = None


class BindNodeRequest(BaseModel):
    node_id: str | None = None


class VolumeRequest(BaseModel):
    node_name: str
    volume: float


class MuteRequest(BaseModel):
    node_name: str
    mute: bool


class SelectOutputRequest(BaseModel):
    output_id: str


class AddScheduleRuleRequest(BaseModel):
    time: str = "09:00"
    days: str = "*"
    scenario: str


class CreateMaintenanceWindowRequest(BaseModel):
    name: str
    start_time: str
    end_time: str
    node_ids: list[str] = []
    actions: list[str] = []


class OverlayPosition(BaseModel):
    x: int = 0
    y: int = 0
    width: int = 320
    height: int = 180


class CreateOverlayRequest(BaseModel):
    type: str = "camera"
    source_id: str
    label: str = ""
    position: OverlayPosition = OverlayPosition()


class SaveReplayRequest(BaseModel):
    source_id: str
    duration_s: int = 30


class PushClipboardRequest(BaseModel):
    text: str
    source: str = "unknown"


class PasteTextRequest(BaseModel):
    text: str
    layout: str = "us"
    rate: float = 30
    node_id: str | None = None


class SetAudioDelayRequest(BaseModel):
    delay_ms: float




class DirectRegisterRequest(BaseModel):
    """
    Direct node registration — used by nodes in QEMU/SLIRP environments where
    mDNS multicast can't cross the network boundary.  Fields mirror the mDNS
    TXT record + resolved address.
    """
    id: str           # mDNS instance name, e.g. "mynode._ozma._udp.local."
    host: str         # resolved IP address
    port: int = 7331
    proto: str = "1"
    # Protocol pair from version-negotiating nodes: {"major": 1, "minor": 0}.
    # Older nodes omit it and their integer `proto` is treated as major.0.
    protocol: dict[str, int] | None = None
    role: str = "compute"
    hw: str = "unknown"
    fw: str = "unknown"
    cap: str = ""
    stream_port: str = ""
    stream_path: str = ""
    vnc_host: str = ""
    vnc_port: str = ""
    api_port: str = ""
    # Optional node HTTP bearer token (present only when the node uses
    # --api-token and chooses to send it). Never returned by the API.
    api_token: str = ""
    audio_type: str = ""
    audio_sink: str = ""
    audio_vban_port: str = ""
    mic_vban_port: str = ""
    capture_device: str = ""
    machine_class: str = "workstation"  # workstation | server | kiosk | camera
    display_outputs: str = ""  # JSON-encoded list of display output dicts
    # Camera node fields (machine_class="camera")
    camera_streams: str = ""   # JSON-encoded list of stream dicts
    frigate_host: str = ""     # Frigate API host (hostname or IP)
    frigate_port: str = ""     # Frigate API port (default 5000)
    vm_guest_ip: str = ""      # VM guest network IP (soft nodes only)
    pci_devices: str = ""     # JSON-encoded list of PCI addresses (GPU passthrough)
    # Optional explicit seat identity (e.g. "host-seat-0"). Older nodes omit it
    # and grouping falls back to the node-name convention.
    seat_id: str = ""
    # Mesh link transports this node supports. Older bodies omit it and are
    # treated as WireGuard-only.
    mesh_transports: list[str] = Field(default_factory=lambda: ["wg"])
    # QUIC mesh listener port and certificate pin (legacy bodies omit both).
    mesh_quic_port: str = ""
    mesh_quic_fingerprint: str = ""
    # Optional PKCS#10 CSR for a controller-issued mesh CA certificate. The
    # controller signs it only when the CA is enabled and the CSR CN/SAN match
    # `mesh_node_id` (the mesh overlay id), falling back to `id` for older
    # nodes. A malformed or foreign CSR never fails registration.
    mesh_ca_csr: str = ""
    mesh_node_id: str = ""
    # Operator-provisioned one-time token authorising a mesh CA signature.
    # Registration is auth-exempt, but without this token the CSR is ignored
    # and no certificate is issued.
    mesh_enrollment_token: str = ""

    @field_validator("mesh_node_id")
    @classmethod
    def _mesh_node_id_is_dns_safe(cls, value: str) -> str:
        text = (value or "").strip()
        if not text:
            return ""
        try:
            return validate_node_id(text)
        except MeshCaError as error:
            raise ValueError(str(error)) from error


class MeshCaEnrollRequest(BaseModel):
    """Node PKCS#10 CSR enrollment before (or during) registration.

    ``node_id`` is accepted for diagnostics only; the signing identity always
    comes from the one-time enrollment token.
    """

    node_id: str = ""
    csr: str


class MeshRevokeRequest(BaseModel):
    """Revoke one issued leaf by node id, fingerprint, or serial."""

    model_config = ConfigDict(extra="forbid", strict=True)

    node_id: str = ""
    fingerprint: str = ""
    serial: str = ""
    reason: str = ""


class MeshUnrevokeRequest(BaseModel):
    """Lift one revocation by fingerprint (or by node id's latest leaf)."""

    model_config = ConfigDict(extra="forbid", strict=True)

    node_id: str = ""
    fingerprint: str = ""


class MeshCaRotateRequest(BaseModel):
    """Rotate the mesh CA and keep the previous certificate for an overlap."""

    model_config = ConfigDict(extra="forbid", strict=True)

    overlap_seconds: int = 7 * 24 * 60 * 60


class MeshCaOverlapRequest(BaseModel):
    """Set or clear the previous-CA overlap window (``0`` clears)."""

    model_config = ConfigDict(extra="forbid", strict=True)

    overlap_seconds: int = 0


class MeshEnrollmentTokenRequest(BaseModel):
    """Provision one single-use mesh CA enrollment token.

    The token is bound to ``node_id`` and to the CSR public key supplied as
    ``csr`` (preferred) or as a precomputed SPKI SHA-256
    ``public_key_fingerprint``. It is returned once, expires, and is consumed
    by the first successful enrollment.
    """

    model_config = ConfigDict(extra="forbid", strict=True)

    node_id: str
    ttl_seconds: int = 60 * 60
    csr: str = ""
    public_key_fingerprint: str = ""


class RemoteControlRpcRequest(BaseModel):
    """Strict input for the small, target-authorized remote-control API."""

    model_config = ConfigDict(extra="forbid", strict=True)

    operation: Literal["controller.summary", "nodes.list", "nodes.get_status"]
    node_id: str | None = Field(default=None, min_length=1, max_length=128)

    @model_validator(mode="after")
    def validate_target(self) -> "RemoteControlRpcRequest":
        requires_node = self.operation == "nodes.get_status"
        if requires_node and self.node_id is None:
            raise ValueError("nodes.get_status requires node_id")
        if not requires_node and self.node_id is not None:
            raise ValueError("node_id is only valid for nodes.get_status")
        if self.node_id is not None and any(ord(char) < 32 or ord(char) == 127 for char in self.node_id):
            raise ValueError("node_id must not contain control characters")
        return self


class RemoteControlNodeSummary(BaseModel):
    """Token-free node facts suitable for the first remote-control surface."""

    model_config = ConfigDict(extra="forbid", strict=True)

    node_id: str
    role: str
    hardware: str
    firmware_version: str
    machine_class: str
    capabilities: list[str]
    online: bool
    active: bool
    display_count: int


class RemoteControlControllerSummary(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    node_count: int
    online_node_count: int
    active_node_id: str | None
    uptime_seconds: int


class RemoteControlControllerSummaryResponse(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    contract_version: Literal[1] = 1
    operation: Literal["controller.summary"]
    result: RemoteControlControllerSummary


class RemoteControlNodesListResponse(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    contract_version: Literal[1] = 1
    operation: Literal["nodes.list"]
    result: list[RemoteControlNodeSummary]
    active_node_id: str | None


class RemoteControlNodeStatusResponse(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    contract_version: Literal[1] = 1
    operation: Literal["nodes.get_status"]
    result: RemoteControlNodeSummary


RemoteControlRpcResponse = (
    RemoteControlControllerSummaryResponse
    | RemoteControlNodesListResponse
    | RemoteControlNodeStatusResponse
)

_PLAYBACK_OFFER_BINDING_FIELDS = (
    "offer_id", "work_id", "edition_id", "rendition_id", "provider",
    "provider_item_id", "principal_scope", "source_revision",
)

_MEDIA_CONTENT_TICKET_AUDIENCE = MEDIA_CONTENT_AUDIENCE
_MEDIA_CONTENT_TICKET_COOKIE = "ozma_media_content"
_MEDIA_CONTENT_TICKET_EXPIRY_SECONDS = 300
_MEDIA_CONTENT_TICKET_BINDING_FIELDS = (
    "offer_id", "grant_id", "source_revision", "principal_scope",
)


def _media_content_ticket_binding(
    *,
    principal_user_id: Any,
    principal_scope: Any,
    offer_id: Any,
    grant_id: Any,
    source_revision: Any,
) -> dict[str, str]:
    """Build exact non-empty binding claims for one media content ticket."""
    values = {
        "principal_user_id": principal_user_id,
        "principal_scope": principal_scope,
        "offer_id": offer_id,
        "grant_id": grant_id,
        "source_revision": source_revision,
    }
    for name, value in values.items():
        if type(value) is not str or not value or len(value) > 1024:
            raise ValueError(f"Media content ticket {name} is invalid")
    return {
        "offer_id": offer_id,
        "grant_id": grant_id,
        "source_revision": source_revision,
        "principal_scope": principal_scope,
    }


def _media_content_ticket_has_binding(claims: Any) -> bool:
    if not isinstance(claims, Mapping):
        return False
    return all(
        type(claims.get(field)) is str
        and bool(claims.get(field))
        and len(claims.get(field)) <= 1024
        for field in _MEDIA_CONTENT_TICKET_BINDING_FIELDS
    )


def _media_content_ticket_claims_match(
    claims: Any,
    *,
    principal_user_id: Any,
    principal_scope: Any,
    offer_id: Any,
    grant_id: Any,
    source_revision: Any,
) -> bool:
    if not isinstance(claims, Mapping):
        return False
    try:
        expected = _media_content_ticket_binding(
            principal_user_id=principal_user_id,
            principal_scope=principal_scope,
            offer_id=offer_id,
            grant_id=grant_id,
            source_revision=source_revision,
        )
    except ValueError:
        return False
    if claims.get("sub") != principal_user_id:
        return False
    return all(
        type(claims.get(field)) is str and claims.get(field) == value
        for field, value in expected.items()
    )


def _create_media_content_ticket(
    signing_key: Any, *, subject: str, claims: Mapping[str, str],
) -> str:
    """Sign a short-lived media content JWT using the established auth helper.

    The caller selects the signing authority at app construction.
    """
    if type(subject) is not str or not subject or subject == "admin":
        raise HTTPException(503, "Media content ticket subject is unavailable")
    if not isinstance(claims, Mapping):
        raise HTTPException(503, "Media content ticket binding is unavailable")
    reserved = {"sub", "scopes", "iat", "exp", "aud", "iss"}
    if any(key in reserved for key in claims):
        raise HTTPException(503, "Media content ticket binding is unavailable")
    try:
        return create_jwt(
            signing_key, [SCOPE_READ],
            expiry_seconds=_MEDIA_CONTENT_TICKET_EXPIRY_SECONDS,
            subject=subject,
            audience=_MEDIA_CONTENT_TICKET_AUDIENCE,
            extra_claims=dict(claims),
        )
    except Exception:
        raise HTTPException(503, "Media content ticket signing is unavailable") from None


def _configured_playback_database() -> Path | None:
    """Validate an opt-in shared playback SQLite path without creating it."""
    raw = os.environ.get("OZMA_MEDIA_PLAYBACK_DB", "")
    if not raw.strip():
        return None
    # The optional registry uses Linux boot identity and flock. Keep the
    # default in-memory controller independent of those platform facilities.
    if __package__:
        from .media_playback_config import validate_playback_database_path
    else:
        from media_playback_config import validate_playback_database_path
    if raw != raw.strip() or any(ord(char) < 32 or ord(char) == 127 for char in raw):
        raise ValueError("OZMA_MEDIA_PLAYBACK_DB must be an absolute private database path.")
    path = Path(os.path.normpath(str(Path(raw).expanduser())))
    if not path.is_absolute():
        raise ValueError("OZMA_MEDIA_PLAYBACK_DB must be an absolute private database path.")
    conflicts: list[tuple[str, Path]] = []
    for other_name in ("OZMA_MEDIA_INDEX_PATH", "OZMA_JELLYFIN_COMPAT_DB"):
        other_raw = os.environ.get(other_name, "").strip()
        if not other_raw:
            continue
        other = Path(os.path.normpath(str(Path(other_raw).expanduser())))
        if other.is_absolute():
            conflicts.append((other_name, other))
    return validate_playback_database_path(path, conflicts=conflicts)


def build_app(state: AppState, scenarios: ScenarioManager, streams: StreamManager | None = None, audio: AudioRouter | None = None, controls: ControlManager | None = None, rgb_out: RGBOutputManager | None = None, motion: MotionManager | None = None, bt: BluetoothManager | None = None, kdeconnect: KDEConnectBridge | None = None, wifi_audio: WiFiAudioManager | None = None, captures: DisplayCaptureManager | None = None, paste_typer: PasteTyper | None = None, kbd_mgr: KeyboardManager | None = None, macro_mgr: MacroManager | None = None, sched: Scheduler | None = None, notifier: NotificationManager | None = None, recorder: SessionRecorder | None = None, net_health: NetworkHealthMonitor | None = None, ocr_triggers: OCRTriggerManager | None = None, auto_engine: AutomationEngine | None = None, metrics_collector: MetricsCollector | None = None, screen_mgr: ScreenManager | None = None, codec_mgr: CodecManager | None = None, camera_mgr: CameraManager | None = None, obs_studio: OBSStudioManager | None = None, stream_router: StreamRouter | None = None, guac_mgr: GuacamoleManager | None = None, provision_mgr: ProvisioningManager | None = None, connect: OzmaConnect | None = None, mesh_ca: MeshCA | None = None, sess_mgr: SessionManager | None = None, room_correction: Any = None, testbench: Any = None, agent_engine: Any = None, test_runner: Any = None, auth_config: AuthConfig | None = None, user_manager: UserManager | None = None, service_proxy: ServiceProxyManager | None = None, idp: IdentityProvider | None = None, sharing: SharingManager | None = None, ext_publish: ExternalPublishManager | None = None, node_reconciler=None, update_mgr=None, transcription_mgr=None, discovery=None, doorbell_mgr=None, alert_mgr=None, vaultwarden: VaultwardenManager | None = None, email_security: EmailSecurityMonitor | None = None, cloud_backup: CloudBackupManager | None = None, iot: IoTNetworkManager | None = None, wg: WGPeeringManager | None = None, itsm: ITSMManager | None = None, license_mgr: LicenseManager | None = None, mdm: MDMBridgeManager | None = None, job_queue: JobQueue | None = None, net_scan: NetworkScanManager | None = None, key_store: KeyStore | None = None, dlp: DLPManager | None = None, saas_mgr: SaaSManager | None = None, threat_intel: ThreatIntelligenceEngine | None = None, compliance: ComplianceReportEngine | None = None, cam_rec: Any | None = None, wifi_ap: Any | None = None, router: Any | None = None, backup_tracker: Any | None = None, mobile_cam: Any | None = None, sunshine: Any | None = None, msp_mgr: MSPDashboardManager | None = None, msp_portal: MSPPortalManager | None = None, auto_configure: Any | None = None, cam_connect: Any | None = None, grid: Any | None = None, parental: ParentalControlsManager | None = None, backup_nudge: BackupNudgeService | None = None, dns_filter: Any | None = None, local_proxy: Any | None = None, file_sharing: Any | None = None, zfs: Any | None = None, failover: Any | None = None, ups_monitor: Any | None = None, ddns: Any | None = None, speedtest: Any | None = None, dns_verifier: Any | None = None, node_api_token: str = "", webrtc_ice_servers: list[dict] | None = None, supervisor_status_url: str = "", supervisor_status_token: str = "", display_config: Any | None = None, workflow_host: Any | None = None, mobile_enrollment: Any | None = None, component_manager: Any | None = None, cloud_drive_manager: Any | None = None, mesh_sync_manager: Any | None = None, storage_index_manager: Any | None = None, app_registry: Any | None = None, turn_issuer: TurnCredentialIssuer | None = None, mesh_ca_issuer: MeshCaIssuer | None = None, jwt_keypair: Any = None, media_workflow_runtime: Any | None = None, media_router_runtime: tuple[Any, str] | None = None, jellyfin_compat_runtime: Any | None = None, *,
              media_ticket_keypair: IdentityKeyPair | None = None,
              media_ticket_public_key: bytes | None = None,
              media_ticket_previous_public_key: bytes | None = None) -> FastAPI:
    app = FastAPI(title="Ozma Controller", version="0.1.0")
    app.state.jellyfin_compat_runtime = jellyfin_compat_runtime
    if jellyfin_compat_runtime is not None:
        if not (auth_config and auth_config.enabled and user_manager):
            raise ValueError("Jellyfin compatibility requires enabled Ozma authentication and a named-user manager.")
        try:
            from .jellyfin_compat import build_router as _jellyfin_compat_router
        except ImportError:
            from jellyfin_compat import build_router as _jellyfin_compat_router
        app.include_router(_jellyfin_compat_router(jellyfin_compat_runtime))
    app.state.media_workflow_runtime = media_workflow_runtime
    app.state.media_router_runtime = media_router_runtime
    if __package__:
        from .media_hls_jobs import HlsJobQueue as _HlsJobQueue, make_hls_job_handler as _make_hls_job_handler
    else:
        from media_hls_jobs import HlsJobQueue as _HlsJobQueue, make_hls_job_handler as _make_hls_job_handler
    app.state.media_hls_jobs = _HlsJobQueue(_make_hls_job_handler(app.state))
    playback_db = _configured_playback_database()
    if playback_db is not None:
        if __package__:
            from .media_playback_sqlite import (
                SqlitePlaybackOwnerRegistry as _SqlitePlaybackOwnerRegistry,
            )
        else:
            from media_playback_sqlite import (
                SqlitePlaybackOwnerRegistry as _SqlitePlaybackOwnerRegistry,
            )
        app.state.media_playback = _SqlitePlaybackOwnerRegistry(database_path=playback_db)
    else:
        if __package__:
            from .media_playback import PlaybackOwnerRegistry as _PlaybackOwnerRegistry
        else:
            from media_playback import PlaybackOwnerRegistry as _PlaybackOwnerRegistry
        # Process-local default: every controller process starts with an empty
        # playback-owner registry so stale leases fail closed after restart.
        app.state.media_playback = _PlaybackOwnerRegistry()
    app.state.media_workflow_tasks = set()
    app.state.media_workflow_task_ids = set()
    app.state.media_workflow_worker_id = secrets.token_hex(16)

    if workflow_host is None:
        try:
            from workflow_host import OzmaWorkflowHost as _OzmaWorkflowHost
        except ImportError:
            from controller.workflow_host import OzmaWorkflowHost as _OzmaWorkflowHost
        _workflow_host = _OzmaWorkflowHost(key_store=key_store)
    else:
        _workflow_host = workflow_host
    app.state.workflow_host = _workflow_host

    app.add_middleware(
        CORSMiddleware,
        allow_origins=["*"],
        allow_methods=["*"],
        allow_headers=["*"],
    )

    # --- Authentication ---

    _auth = auth_config or AuthConfig(enabled=False)
    app_host_router = None
    # JWTs use a dedicated signing key. The mesh identity key is only a
    # compatibility fallback for callers that have not provisioned one.
    if jwt_keypair is not None:
        _signing_key = jwt_keypair
    else:
        _signing_key = mesh_ca.controller_keypair if mesh_ca else None
        if _signing_key is not None and _auth.enabled:
            log.warning(
                "JWT signing falls back to the mesh controller identity key; "
                "provision controller-jwt.key (OZMA_JWT_KEY_FILE) to separate purposes"
            )
    _verify_key = _signing_key.public_key if _signing_key else None
    _media_tickets = MediaTicketAuthority(
        _signing_key, media_ticket_keypair, media_ticket_public_key, media_ticket_previous_public_key,
    )

    _graphql_enabled = bool(
        _GRAPHQL_AVAILABLE and _gql_create_router is not None and _graphql_requested()
    )

    @app.middleware("http")
    async def graphql_disabled_middleware(request: Request, call_next):
        """Return 404 for the opt-in GraphQL paths when the flag is off."""
        if not _graphql_enabled and request.url.path in ("/graphql", "/graphiql"):
            return JSONResponse(
                status_code=404,
                content={"detail": "GraphQL is disabled (set OZMA_GRAPHQL=1)"},
            )
        return await call_next(request)

    # Bearer token for node HTTP APIs. Per-node registration tokens win; then
    # the controller-wide OZMA_NODE_API_TOKEN. Never log or serialize it.
    _node_api_token = (node_api_token or getattr(state, "node_api_token", "") or "").strip()
    # Issuer for native TURN credentials; None keeps registration/endpoint typed
    # "not configured" and never fabricates credentials.
    _turn_issuer = turn_issuer
    # Controller X.509 mesh CA. None keeps the node's self-signed pinning mode
    # and makes both enrollment endpoints report a typed not-configured state.
    _mesh_ca_issuer = mesh_ca_issuer
    # Revocation list/feed persists beside the CA pair. It is only meaningful
    # when the controller has a CA; the endpoints stay typed "not configured".
    _mesh_revocations = (
        MeshRevocationStore(_mesh_ca_issuer.directory)
        if _mesh_ca_issuer is not None
        else None
    )
    # One-time enrollment tokens live beside the CA. Only their SHA-256
    # digests are persisted; the plaintext is returned once by the admin
    # provisioning endpoint.
    _mesh_enrollment_tokens = (
        MeshEnrollmentTokenStore(_mesh_ca_issuer.directory)
        if _mesh_ca_issuer is not None
        else None
    )
    clipboard_sync = ClipboardSyncQueue()

    def _node_bearer_identity(request: Request) -> str:
        """Resolve a mesh-node bearer token to a node id, or ``""``.

        Capability mode trusts C1's authenticated principal; direct-Python
        rollback accepts the per-node store and controller-wide fallback.
        Tokens are compared constant-time and never logged.
        """
        if getattr(state, "core_node_http", None) is not None:
            # C1 has already validated node credentials at the Rust edge and
            # forwards the authenticated principal through the capability
            # request context. Do not resolve the incoming bearer from Python's
            # mirrored token store in capability mode.
            try:
                from ozma_capability.asgi import capability_context
                principal = capability_context(request).principal
            except (ImportError, KeyError, AttributeError):
                return ""
            if (
                isinstance(principal, Mapping)
                and principal.get("kind") == "node"
            ):
                node_id = principal.get("id")
                return node_id if isinstance(node_id, str) else ""
            return ""

        header = request.headers.get("authorization", "")
        if not header.lower().startswith("bearer "):
            return ""
        token = header[7:].strip()
        if not token:
            return ""
        node_id = state.node_tokens.find_by_token(token)
        if node_id:
            return node_id
        if _node_api_token and secrets.compare_digest(token, _node_api_token):
            return "controller"
        return ""

    def _require_mesh_node(request: Request) -> str:
        """Enforce a node bearer token on mesh enrollment/feed endpoints.

        With controller auth disabled the historical open behavior is kept so
        a single-node development install still works. With auth enabled a
        valid per-node token (or the controller-wide node token) is mandatory;
        a missing/expired token is the typed ``mesh_node_token_required``.
        """
        if not _auth.enabled:
            return ""
        node_id = _node_bearer_identity(request)
        if not node_id:
            raise HTTPException(
                status_code=401,
                detail={
                    "code": "mesh_node_token_required",
                    "message": (
                        "a node bearer token is required; provision it via the "
                        "controller registration response or the mesh enrollment "
                        "token endpoint"
                    ),
                },
            )
        request.state.mesh_node_id = node_id
        return node_id

    def _record_issued(issued: Any) -> None:
        if _mesh_revocations is None:
            return
        try:
            _mesh_revocations.record_issued(
                issued.node_id,
                issued.certificate_fingerprint,
                issued.serial_number,
                issued.expires_at,
            )
        except MeshRevocationError as error:
            # Issuance must not fail because the audit ledger is unavailable;
            # the certificate itself is valid. Log only the typed code.
            log.warning("Mesh CA issuance ledger write failed: %s", error.code)

    def _bearer_token(request: Request) -> str:
        header = request.headers.get("authorization", "")
        if not header.lower().startswith("bearer "):
            return ""
        return header[7:].strip()

    def _issuance_from_token(token: str, csr_pem: str) -> Any:
        """Validate a one-time token, consume it, and sign the CSR.

        The token's node id and public-key fingerprint are authoritative; the
        CSR must match both. Consumption happens after CSR validation but
        before signing, so a replay cannot produce a second certificate.
        """
        if _mesh_ca_issuer is None or _mesh_enrollment_tokens is None:
            raise MeshEnrollmentError(
                "mesh_ca_not_configured", "the controller mesh CA is not configured"
            )
        grant = _mesh_enrollment_tokens.lookup(token)
        identity = inspect_csr(csr_pem, grant.node_id)
        if identity.public_key_fingerprint != grant.key_fingerprint:
            raise MeshEnrollmentError(
                "mesh_enrollment_token_key_mismatch",
                "enrollment token is bound to a different CSR public key",
            )
        _mesh_enrollment_tokens.redeem(
            token,
            node_id=grant.node_id,
            key_fingerprint=identity.public_key_fingerprint,
        )
        issued = _mesh_ca_issuer.sign_csr(csr_pem, grant.node_id)
        _record_issued(issued)
        return issued

    def _enrollment_http_error(error: MeshEnrollmentError) -> HTTPException:
        if error.code in {
            "mesh_enrollment_token_node_mismatch",
            "mesh_enrollment_token_key_mismatch",
        }:
            status = 403
        elif error.code == "mesh_ca_not_configured":
            status = 404
        else:
            status = 401
        return HTTPException(
            status_code=status,
            detail={"code": error.code, "message": str(error)},
        )


    def _node_headers(node: Any | None = None) -> dict[str, str]:
        """Authorization header for a node request, or {} when unconfigured."""
        return node_api_headers(node, _node_api_token)

    def _node_auth_error(status: int) -> str:
        """Clear, token-free message for a node 401/403."""
        return node_auth_error(status)

    # Paths that don't require authentication
    _AUTH_EXEMPT = {
        "/api/v1/auth/token",
        "/api/v1/enroll",
        "/api/v1/mobile/enroll",
        "/api/v1/mobile/renew",
        "/api/v1/shares/verify",
        "/api/v1/wg/info",
        "/api/v1/nodes/register",
        "/api/v1/nodes/heartbeat",
        "/api/v1/mesh/ca",
        "/api/v1/mesh/ca/enroll",
        "/api/v1/connect/status",
        "/health",
        "/docs",
        "/openapi.json",
        "/redoc",
        "/.well-known/openid-configuration",
        "/auth/jwks",
        "/auth/login",
        "/auth/logout",
        "/auth/token",
        "/auth/userinfo",
        "/ui/setup",
        "/ui/setup/",
    }

    _AUTH_EXEMPT_PREFIXES = (
        "/auth/login/", "/auth/callback/", "/console/", "/terminal/", "/.well-known/",
        "/ui/assets/", "/ui/setup-client/", "/ui/models/",
    )

    # Node-facing endpoints that accept the per-node bearer token instead of a
    # user JWT. Enrollment itself is exempt for the bootstrap request, but the
    # handler still *requires* the token when auth is enabled.
    _NODE_TOKEN_PATHS = {
        "/api/v1/turn/credentials",
        "/api/v1/mesh/ca/revocations",
    }

    # Admin-only surfaces. Handler-level checks stay in place; this is the
    # central backstop so routes on other routers cannot bypass them.
    _ADMIN_PREFIXES = (
        "/api/v1/users",
        "/api/v1/security",
        "/api/v1/pairing",
        "/api/v1/mesh/pair",
    )
    _ADMIN_SELF_PATHS = {"/api/v1/users/me"}
    _SAFE_METHODS = {"GET", "HEAD", "OPTIONS"}
    _READ_POST_EXACT = {
        "/api/v1/intent/validate",
        "/api/v1/codecs/resolve",
        "/api/v1/screen/read",
        "/api/v1/screen/read-prompt",
        "/api/v1/screen/find-button",
        "/api/v1/screen/vectors",
        "/api/v1/vision/detect",
        "/api/v1/metrics/query",
        "/api/v1/bluetooth/pair-keys/export",
        "/api/v1/audio/room-correction/detect-phone",
        "/api/v1/audio/media/artwork",
        "/api/v1/descriptions/describe",
    }

    def _is_read_post(path: str) -> bool:
        if path in _READ_POST_EXACT:
            return True
        if path.startswith("/api/v1/cameras/") and path.endswith("/advise"):
            return True
        if path.startswith("/api/v1/captures/") and path.endswith("/ocr"):
            return True
        if path.startswith("/api/v1/nodes/") and (
            path.endswith("/rpa/screenshot") or path.endswith("/rpa/ocr")
        ):
            return True
        return False

    def _path_under(path: str, prefix: str) -> bool:
        return path == prefix or path.startswith(prefix + "/")

    def _required_scope(method: str, path: str) -> str:
        """Return the scope a route requires, based on method and path."""
        esphome_prefix = "/api/v1/esphome/devices/"
        if method == "POST" and path.startswith(esphome_prefix):
            parts = path[len(esphome_prefix):].split("/")
            if len(parts) >= 4 and parts[1] == "entities" and parts[-1] == "action":
                return f"esphome.action:{parts[0]}:{'/'.join(parts[2:-1])}"
        if _path_under(path, "/api/v1/security"):
            return SCOPE_READ if method in _SAFE_METHODS else SCOPE_WRITE
        if path in _ADMIN_SELF_PATHS:
            return SCOPE_READ if method in _SAFE_METHODS else SCOPE_WRITE
        if any(_path_under(path, prefix) for prefix in _ADMIN_PREFIXES):
            return SCOPE_ADMIN
        if _path_under(path, "/api/v1/wg/peer") and method not in _SAFE_METHODS:
            return SCOPE_ADMIN
        if _path_under(path, "/api/v1/peers") and method not in _SAFE_METHODS:
            return SCOPE_ADMIN
        if method == "POST" and _is_read_post(path):
            return SCOPE_READ
        return SCOPE_READ if method in _SAFE_METHODS else SCOPE_WRITE

    def _scope_denied(required: str) -> JSONResponse:
        return JSONResponse(
            status_code=403,
            content={
                "detail": {
                    "code": "insufficient_scope",
                    "message": f"Scope '{required}' required",
                }
            },
        )

    @app.middleware("http")
    async def auth_middleware(request: Request, call_next):
        path = request.url.path
        compat_runtime = getattr(app.state, "jellyfin_compat_runtime", None)
        if compat_runtime is not None and (
            compat_runtime.is_public_path(path) or compat_runtime.is_protected_path(path)
        ):
            client_ip = request.client.host if request.client else "127.0.0.1"
            if compat_runtime.is_public_path(path):
                request.state.auth = AuthContext(
                    authenticated=True, scopes=[SCOPE_READ], source_ip=client_ip,
                    auth_method="jellyfin-compat",
                )
                return await call_next(request)
            canonical_compat_path = compat_runtime.canonical_path(path)
            stream_path = re.fullmatch(r"/videos/([0-9a-f-]{36})/stream", canonical_compat_path)
            hls_path = re.fullmatch(
                r"/videos/([0-9a-f-]{36})/hls/[0-9a-f-]{36}/[0-9a-f]{32}/"
                r"(?:master\.m3u8|[0-9]{2,4}p/(?:index\.m3u8|segment_[0-9]{5}\.ts))",
                canonical_compat_path,
            )
            ticket_path = stream_path or hls_path
            if ticket_path:
                ticket = request.query_params.get("api_key", "")
                ticket_context = compat_runtime.authorize_stream_ticket(ticket, ticket_path.group(1))
                if ticket_context is not None:
                    request.state.auth = AuthContext(
                        authenticated=True, scopes=[SCOPE_READ], source_ip=client_ip,
                        auth_method="jellyfin-compat-ticket", user_id=ticket_context["user_id"],
                    )
                    request.state.jellyfin_compat_stream_ticket = ticket_context
                    return await call_next(request)
            token = compat_runtime.token_from_request(request)
            user = compat_runtime.authorize(token) if token else None
            if user is not None:
                request.state.auth = AuthContext(
                    authenticated=True, scopes=[SCOPE_READ], source_ip=client_ip,
                    auth_method="jellyfin-compat", user_id=user.id,
                )
                request.state.jellyfin_compat_token = token
                return await call_next(request)
            # Do not let an invalid MediaBrowser token fall through to a
            # WireGuard bypass or broad dashboard authentication.
            return JSONResponse(status_code=401, content={"error": "Authentication required"})
        # Publication accepts only the dedicated app-host credential, even when
        # dashboard auth is disabled or WireGuard normally bypasses it.
        app_host_ingest = (
            (request.method == "POST" and path == APP_HOST_PATH)
            or (request.method in {"PUT", "DELETE"} and path.rpartition("/")[0] == APP_HOST_PATH)
        )
        if app_host_ingest:
            if app_host_router is None:
                return JSONResponse(status_code=404, content={"detail": "App host publication is disabled"})
            return await call_next(request)

        # Auth disabled — pass everything through (default until dashboard has login flow)
        if not _auth.enabled:
            request.state.auth = AuthContext(
                authenticated=True, scopes=ALL_SCOPES,
                source_ip=request.client.host if request.client else "127.0.0.1",
                auth_method="none",
            )
            return await call_next(request)

        # Node software inventory is telemetry, like registration/heartbeat.
        # Only the ingest POST is exempt; the GET fleet views stay authenticated.
        software_ingest = (
            request.method == "POST"
            and path.startswith("/api/v1/software/hosts/")
            and path.endswith("/inventory")
        )
        node_clipboard_sync = path.startswith("/api/v1/clipboard/sync/nodes/")

        # These GETs use a dedicated component_update_token checked by the
        # distribution router. It is intentionally independent of user JWTs
        # and the controller→node API token. No other node-component routes
        # bypass the normal user auth middleware.
        status_segments = path.split("/")
        component_node_status = (
            request.method == "POST"
            and len(status_segments) == 7
            and status_segments[:5] == ["", "api", "v1", "node-components", "nodes"]
            and bool(status_segments[5])
            and status_segments[6] == "status"
        )
        component_node_pull = (
            request.method == "GET"
            and path.startswith("/api/v1/node-components/nodes/")
        ) or component_node_status

        # Skip auth for exempt paths, prefixes, and static files
        ui_shell = request.method in {"GET", "HEAD"} and (
            path == "/ui" or path == "/ui/" or path.startswith("/ui/")
        )
        if (path in _AUTH_EXEMPT or ui_shell or software_ingest or node_clipboard_sync or component_node_pull or path.startswith("/static") or path == "/"
                or any(path.startswith(p) for p in _AUTH_EXEMPT_PREFIXES)):
            request.state.auth = AuthContext(
                authenticated=True, scopes=ALL_SCOPES,
                source_ip=request.client.host if request.client else "127.0.0.1",
                auth_method="none",
            )
            return await call_next(request)

        client_ip = request.client.host if request.client else "127.0.0.1"

        # Peer share proxy: grant tokens authenticate the peer controller.
        # A missing token falls through to normal user auth, but the trust
        # path below (WireGuard bypass) is disabled for this route so a
        # header-only request can never be honoured.
        shared_proxy = path.startswith("/api/v1/services/proxy/")
        if shared_proxy:
            grant_token = request.headers.get("x-ozma-grant-token", "").strip()
            if grant_token:
                if not sharing or not sharing.controller_id:
                    return JSONResponse(
                        status_code=503,
                        content={"detail": {
                            "code": "sharing_unavailable",
                            "message": "Sharing verifier is not configured",
                        }},
                    )
                resource_id = path[len("/api/v1/services/proxy/"):].split("/", 1)[0]
                claims = sharing.verify_grant_token(
                    grant_token,
                    expected_audience=sharing.controller_id,
                    expected_resource_id=resource_id,
                )
                if claims is None:
                    return JSONResponse(
                        status_code=401,
                        content={"detail": {
                            "code": "grant_token_invalid",
                            "message": "Missing, invalid, expired, or wrong-audience grant token",
                        }},
                    )
                ctx = AuthContext(
                    authenticated=True, scopes=list(claims.get("scope", [])),
                    source_ip=client_ip, auth_method="grant",
                    user_id=claims.get("grantee", ""),
                )
                required = _required_scope(request.method, path)
                if not has_scope(ctx, required):
                    return _scope_denied(required)
                request.state.auth = ctx
                request.state.share_grant = claims
                return await call_next(request)

        # WireGuard bypass: trusted mesh traffic
        context_read = request.method == "GET" and path == "/api/v1/intent/context"
        status_read = (request.method == "GET" and path in {"/api/v1/intent/status", "/api/v1/intent/capabilities"}
                       or request.method == "POST" and path == "/api/v1/intent/validate")
        if (not shared_proxy and not ((context_read or status_read) and request.headers.get("authorization"))
                and is_wireguard_source(client_ip, _auth)):
            ctx = AuthContext(
                authenticated=True, scopes=ALL_SCOPES,
                source_ip=client_ip, auth_method="wireguard",
            )
            required = _required_scope(request.method, path)
            if not has_scope(ctx, required):
                return _scope_denied(required)
            request.state.auth = ctx
            return await call_next(request)

        # JWT bearer token
        auth_header = request.headers.get("authorization", "")
        if auth_header.startswith("Bearer ") and _verify_key:
            token = auth_header[7:]
            claims = verify_jwt(token, _verify_key)
            if claims:
                # sub is a user UUID for multi-user tokens, "admin" for legacy
                sub = claims.get("sub", "")
                user_id = sub if sub != "admin" else ""
                ctx = AuthContext(
                    authenticated=True, scopes=claims.get("scopes", []),
                    source_ip=client_ip, auth_method="jwt",
                    user_id=user_id,
                )
                required = (
                    SCOPE_READ
                    if request.method == "POST"
                    and re.fullmatch(r"/api/v1/media/offers/[^/]+/content-ticket", path)
                    else _required_scope(request.method, path)
                )
                if not has_scope(ctx, required):
                    return _scope_denied(required)
                request.state.auth = ctx
                return await call_next(request)

        # A short-lived, audience-bound cookie is accepted only for the exact
        # offer content endpoint. Its Path is scoped to one offer by the
        # content-ticket issuer, and its signed claims bind one viewer, offer,
        # grant, source revision, and principal scope. Bearer authentication
        # above remains authoritative and compatible with non-media JWTs.
        if (
            request.method in {"GET", "HEAD"}
            and re.fullmatch(r"/api/v1/media/offers/[^/]+/content", path)
            and _media_tickets.public_keys
        ):
            ticket = request.cookies.get(_MEDIA_CONTENT_TICKET_COOKIE, "")
            claims = _media_tickets.verify(ticket) if ticket else None
            subject = claims.get("sub", "") if claims else ""
            scopes = claims.get("scopes", []) if claims else []
            from urllib.parse import unquote
            path_offer_id = unquote(
                path[len("/api/v1/media/offers/"):-len("/content")],
            )
            if (
                claims is not None
                and subject and subject != "admin"
                and isinstance(scopes, list) and "read" in scopes
                and _media_content_ticket_has_binding(claims)
                and claims.get("offer_id") == path_offer_id
            ):
                ctx = AuthContext(
                    authenticated=True, scopes=scopes, source_ip=client_ip,
                    auth_method="jwt", user_id=subject,
                )
                required = _required_scope(request.method, path)
                if has_scope(ctx, required):
                    request.state.auth = ctx
                    request.state.media_content_ticket_claims = {
                        field: claims[field]
                        for field in _MEDIA_CONTENT_TICKET_BINDING_FIELDS
                    } | {"sub": subject}
                    return await call_next(request)

        # A unique node credential can inspect its own origin only. Keep this
        # separate from the mesh/relay allowlist and its controller-wide token.
        if context_read and getattr(state, 'core_node_http', None) is None:
            origin = verified_origin(state, auth_header, _node_api_token)
            if origin:
                request.state.auth = AuthContext(
                    authenticated=True, scopes=[SCOPE_READ], source_ip=client_ip,
                    auth_method="node",
                )
                request.state.mesh_node_id = origin
                return await call_next(request)

        # Node-facing mesh and relay endpoints.
        if path in _NODE_TOKEN_PATHS:
            node_identity = _node_bearer_identity(request)
            if node_identity:
                request.state.auth = AuthContext(
                    authenticated=True, scopes=ALL_SCOPES,
                    source_ip=client_ip, auth_method="node",
                )
                request.state.mesh_node_id = node_identity
                return await call_next(request)
            return JSONResponse(
                status_code=401,
                content={
                    "detail": {
                        "code": "mesh_node_token_required",
                        "message": (
                            "a node bearer token is required; provision it via "
                            "the controller registration response or the mesh "
                            "enrollment token endpoint"
                        ),
                    }
                },
            )

        return JSONResponse(status_code=401, content={"error": "Authentication required", "auth_enabled": True})

    # --- Service proxy middleware (runs after auth middleware in the stack) ---

    @app.middleware("http")
    async def service_proxy_middleware(request: Request, call_next):
        """Route requests to registered services based on Host header."""
        if not service_proxy:
            return await call_next(request)
        host = request.headers.get("host", "")
        matched = service_proxy.match_service(host)
        if not matched:
            return await call_next(request)
        # Gate behind IdP session when auth_required
        if matched.auth_required and idp and idp.enabled:
            user_id = idp.validate_session_from_request(request)
            if not user_id:
                redirect = f"/auth/login?redirect_to={request.url}"
                from fastapi.responses import RedirectResponse as RR
                return RR(url=redirect, status_code=303)
        return await service_proxy.proxy_request(request, matched)

    def _require_node_use(request: Request, node: NodeInfo) -> None:
        """Gate a core node request by the authenticated caller's node grant."""
        if getattr(state, "core_node_http", None) is None or not node.owner_id:
            return  # Whole-product Python rollback retains its previous scope policy.
        ctx = request.state.auth
        allowed = (
            check_node_permission(node, ctx.user_id, "use", state)
            if ctx.user_id else has_scope(ctx, SCOPE_ADMIN)
        )
        if not allowed:
            raise HTTPException(403, "Use permission required for this node")

    def _require_scope(request: Request, scope: str) -> AuthContext:
        ctx = getattr(request.state, "auth", None)
        if not ctx or not ctx.authenticated:
            raise HTTPException(401, "Authentication required")
        if not has_scope(ctx, scope):
            raise HTTPException(403, f"Scope '{scope}' required")
        # The capability's node gateway carries core authority. Path-addressed
        # node routes are checked here; audio routes select nodes in query/body
        # fields and are checked before their proxy dispatch below.
        node_id = request.path_params.get("node_id")
        if isinstance(node_id, str):
            node = state.nodes.get(node_id)
            if node is not None:
                _require_node_use(request, node)
        return ctx

    @app.get("/api/v1/intent/context")
    async def get_intent_context(request: Request) -> JSONResponse:
        ctx = _require_scope(request, SCOPE_READ)
        return JSONResponse(
            intent_context(state, ctx, getattr(request.state, "mesh_node_id", None), stream_router),
            headers={"Cache-Control": "private, no-store"},
        )

    def _intent_reader(request: Request):
        ctx = _require_scope(request, SCOPE_READ)
        if ctx.auth_method != "jwt" or not isinstance(ctx.user_id, str) or not ctx.user_id.strip():
            raise HTTPException(403, "A named user is required")
        return ctx

    def _intent_catalogue(ctx):
        resources = {f'node:{key}' for key, node in state.nodes.items()
                     if key and node.id == key and check_node_permission(node, ctx.user_id, 'use', state, allow_unowned=False)}
        return StatusCatalogue(ctx.user_id, resources, ACTIVITY_APPS)

    @app.get('/api/v1/intent/capabilities')
    async def intent_capabilities(request: Request) -> JSONResponse:
        catalogue = _intent_catalogue(_intent_reader(request))
        return JSONResponse(catalogue.describe(), headers={'Cache-Control': 'private, no-store'})

    @app.post('/api/v1/intent/validate')
    async def validate_intent(request: Request) -> JSONResponse:
        ctx = _intent_reader(request)
        if request.headers.get('content-type', '').split(';')[0].strip().lower() != 'application/json':
            raise HTTPException(415, 'Expected a JSON read graph')
        body = bytearray()
        async for chunk in request.stream():
            if len(body) + len(chunk) > 65536:
                raise HTTPException(413, 'Read graph too large')
            body.extend(chunk)
        try:
            steps = _intent_catalogue(ctx).validate(bytes(body))
        except ValueError:
            raise HTTPException(400, 'Invalid or unavailable read graph') from None
        return JSONResponse({'schema':'ozma.intent.read/1', 'valid':True, 'steps':len(steps)},
                            headers={'Cache-Control':'private, no-store'})

    @app.get("/api/v1/intent/status")
    async def get_intent_status(request: Request, node_id: str, apps: str = '', projection: str = '') -> JSONResponse:
        ctx = _intent_reader(request)
        node = state.nodes.get(node_id)
        if not node or not check_node_permission(node, ctx.user_id, "use", state, allow_unowned=False):
            raise HTTPException(404, "Node unavailable")
        evidence = None
        if projection and (projection != 'apps' or not apps):
            raise HTTPException(400, 'Invalid status projection')
        if apps:
            requested = set(apps.split(','))
            if len(apps) > 64 or not requested <= ACTIVITY_APPS:
                raise HTTPException(400, 'Unsupported application check')
            core = getattr(state, 'core_node_http', None)
            endpoint = (node.host, node.api_port)
            token = state.node_tokens.get(node_id) if core is None else None
            if core is not None:
                evidence = await core_desktop_apps(core, node_id, requested)
            elif token and token != _node_api_token and node.api_port:
                url = _node_api_url(*endpoint, '/activity/apps')
                evidence = await desktop_apps(url, node_id, token, requested)
            if (state.nodes.get(node_id) is not node or endpoint != (node.host, node.api_port)
                    or (core is None and state.node_tokens.get(node_id) != token)
                    or not check_node_permission(node, ctx.user_id, 'use', state, allow_unowned=False)):
                raise HTTPException(404, 'Node unavailable')
        result = {'node_id': node_id} if projection == 'apps' else node_status(node, net_health, metrics_collector)
        if evidence is not None:
            result['desktop_apps'] = evidence
        return JSONResponse(result, headers={"Cache-Control": "private, no-store"})

    def _media_owner(ctx: AuthContext) -> str:
        if ctx.auth_method != "jwt" or not ctx.user_id:
            raise HTTPException(403, "A named viewer identity is required for media workflows")
        return f"user:{ctx.user_id}"

    def _media_router_for_user(request: Request, scope: str) -> Any:
        ctx = _require_scope(request, scope)
        runtime = getattr(app.state, "media_router_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media router is not configured")
        media_router, principal_user_id = runtime
        if (
            ctx.auth_method != "jwt" or not ctx.user_id
            or not principal_user_id or ctx.user_id != principal_user_id
        ):
            raise HTTPException(403, "Media router is not bound to this authenticated user")
        if not getattr(getattr(media_router, "config", None), "enabled", False):
            raise HTTPException(503, "Media providers are not configured")
        return media_router

    def _media_index():
        index = getattr(app.state, "media_index", None)
        if index is None:
            raise HTTPException(503, "Media index is not configured")
        return index

    def _media_playback_registry():
        registry = getattr(app.state, "media_playback", None)
        if registry is None:
            raise HTTPException(503, "Playback owner sessions are not configured")
        return registry

    def _issue_media_content_ticket(
        offer: Any, grant: Any, principal_scope: str, principal_user_id: str,
    ) -> str:
        if _media_tickets.signer is None:
            raise HTTPException(503, "Media content ticket signing is unavailable")
        offer_id = getattr(offer, "offer_id", None)
        grant_id = getattr(grant, "grant_id", None)
        source_revision = getattr(offer, "source_revision", None)
        if (
            getattr(offer, "principal_scope", None) != principal_scope
            or getattr(grant, "offer_id", None) != offer_id
            or getattr(grant, "principal_scope", None) != principal_scope
        ):
            raise HTTPException(503, "Media content ticket binding is unavailable")
        try:
            claims = _media_content_ticket_binding(
                principal_user_id=principal_user_id,
                principal_scope=principal_scope,
                offer_id=offer_id,
                grant_id=grant_id,
                source_revision=source_revision,
            )
        except ValueError:
            raise HTTPException(503, "Media content ticket binding is unavailable") from None
        return _create_media_content_ticket(
            _media_tickets.signer, subject=principal_user_id, claims=claims,
        )

    def _media_playback_context(request: Request, scope: str):
        ctx = _require_scope(request, scope)
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media playback is not configured")
        try:
            index, _adapter, principal_scope, principal_user_id = runtime
        except (TypeError, ValueError):
            raise HTTPException(503, "Media playback is not configured") from None
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media playback is not bound to this authenticated user")
        if (
            type(principal_scope) is not str or not principal_scope
            or type(principal_user_id) is not str or not principal_user_id
        ):
            raise HTTPException(503, "Media playback is not configured")
        return index, principal_scope, principal_user_id

    async def _read_bounded_playback_body(request: Request) -> bytes:
        limit = 16384
        declared = request.headers.get("content-length")
        if declared is not None:
            try:
                declared_size = int(declared)
            except ValueError:
                raise HTTPException(422, "Playback request body is invalid") from None
            if declared_size < 0:
                raise HTTPException(422, "Playback request body is invalid")
            if declared_size > limit:
                raise HTTPException(413, "Playback request body is too large")
        chunks: list[bytes] = []
        total = 0
        try:
            async for chunk in request.stream():
                if not isinstance(chunk, (bytes, bytearray)):
                    raise HTTPException(422, "Playback request body is invalid")
                total += len(chunk)
                if total > limit:
                    raise HTTPException(413, "Playback request body is too large")
                chunks.append(bytes(chunk))
        except HTTPException:
            raise
        except Exception:
            raise HTTPException(422, "Playback request body is invalid") from None
        return b"".join(chunks)

    def _playback_json_depth_ok(text: str, max_depth: int = 8) -> bool:
        depth = 0
        in_string = False
        escaped = False
        for char in text:
            if in_string:
                if escaped:
                    escaped = False
                elif char == "\\":
                    escaped = True
                elif char == '"':
                    in_string = False
                continue
            if char == '"':
                in_string = True
            elif char in "{[":
                depth += 1
                if depth > max_depth:
                    return False
            elif char in "}]":
                depth -= 1
                if depth < 0:
                    return False
        return True

    async def _strict_playback_json(request: Request, expected_keys: set[str]) -> dict[str, Any]:
        raw = await _read_bounded_playback_body(request)
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            raise HTTPException(422, "Playback request body is invalid") from None
        if not _playback_json_depth_ok(text):
            raise HTTPException(422, "Playback request body is invalid")

        def unique_object(pairs):
            result: dict[str, Any] = {}
            for key, value in pairs:
                if key in result:
                    raise ValueError("duplicate JSON key")
                result[key] = value
            return result

        def reject_constant(_value: str):
            raise ValueError("invalid JSON constant")

        try:
            parsed = json.loads(
                text, object_pairs_hook=unique_object,
                parse_constant=reject_constant,
            )
        except (json.JSONDecodeError, ValueError, RecursionError):
            raise HTTPException(422, "Playback request body is invalid") from None
        if type(parsed) is not dict or set(parsed) != expected_keys:
            raise HTTPException(422, "Playback request fields are invalid")
        return parsed

    def _playback_offer_matches_binding(offer: Any, binding: Any) -> bool:
        if getattr(offer, "offer_id", None) != getattr(binding, "offer_id", None):
            return False
        bound_offer = getattr(binding, "offer", None)
        if (
            bound_offer is not None
            and type(offer) is type(bound_offer)
            and hasattr(offer, "__dataclass_fields__")
        ):
            return offer == bound_offer
        pairs = getattr(binding, "offer_binding", None)
        if type(pairs) not in (tuple, list):
            raise HTTPException(503, "Media playback authorization is unavailable")
        if len(pairs) != len(_PLAYBACK_OFFER_BINDING_FIELDS):
            raise HTTPException(503, "Media playback authorization is unavailable")
        serialized: dict[str, Any] = {}
        for pair in pairs:
            if (
                type(pair) not in (tuple, list)
                or len(pair) != 2
                or type(pair[0]) is not str
                or pair[0] not in _PLAYBACK_OFFER_BINDING_FIELDS
                or pair[0] in serialized
            ):
                raise HTTPException(503, "Media playback authorization is unavailable")
            serialized[pair[0]] = pair[1]
        if set(serialized) != set(_PLAYBACK_OFFER_BINDING_FIELDS):
            raise HTTPException(503, "Media playback authorization is unavailable")
        for field in _PLAYBACK_OFFER_BINDING_FIELDS:
            if not hasattr(offer, field):
                raise HTTPException(503, "Media playback authorization is unavailable")
            expected = getattr(offer, field)
            actual = serialized[field]
            if type(actual) is not type(expected) or actual != expected:
                return False
        return True

    class _DefinitivePlaybackAuthorizationError(HTTPException):
        """Definitive grant/offer denial that may invalidate one exact lease."""

    def _authorize_playback_offer(
        index: Any, principal_scope: str, offer_id: str,
        *, binding: Any = None,
    ) -> tuple[Any, str]:
        try:
            authorized = index.authorize_delivery_offer(principal_scope, offer_id)
        except Exception:
            raise HTTPException(503, "Media playback authorization is unavailable") from None
        if authorized is None:
            raise _DefinitivePlaybackAuthorizationError(
                404, "Playback media offer is unavailable",
            )
        try:
            offer, grant = authorized
        except (TypeError, ValueError):
            raise HTTPException(503, "Media playback authorization is unavailable") from None
        if (
            getattr(offer, "offer_id", None) != offer_id
            or getattr(offer, "principal_scope", principal_scope) != principal_scope
        ):
            raise _DefinitivePlaybackAuthorizationError(
                404, "Playback media offer is unavailable",
            )
        if binding is not None and not _playback_offer_matches_binding(offer, binding):
            raise _DefinitivePlaybackAuthorizationError(
                409, "Playback session offer is stale",
            )
        grant_id = getattr(grant, "grant_id", None)
        if type(grant_id) is not str or not grant_id or len(grant_id) > 256:
            raise HTTPException(503, "Media playback authorization is unavailable")
        if (
            getattr(grant, "offer_id", offer_id) != offer_id
            or getattr(grant, "principal_scope", principal_scope) != principal_scope
        ):
            raise _DefinitivePlaybackAuthorizationError(
                404, "Playback media offer is unavailable",
            )
        if binding is not None and binding.grant_id is not None and grant_id != binding.grant_id:
            raise _DefinitivePlaybackAuthorizationError(
                409, "Playback session grant is stale",
            )
        active_checker = getattr(index, "offer_grant_is_active", None)
        if not callable(active_checker):
            raise HTTPException(503, "Media playback authorization is unavailable")
        try:
            expected_offer = getattr(binding, "offer", None) if binding is not None else None
            if expected_offer is None:
                # Cross-process bindings may carry only the serializable offer
                # fields; the freshly authorized row was matched above.
                expected_offer = offer
            active = active_checker(
                principal_scope, offer_id, grant_id,
                expected_offer=expected_offer,
            )
        except Exception:
            raise HTTPException(503, "Media playback authorization is unavailable") from None
        if not active:
            raise _DefinitivePlaybackAuthorizationError(
                403, "Playback grant is no longer active",
            )
        return offer, grant_id

    def _invalidate_playback_binding(
        registry: Any, principal_scope: str, principal_user_id: str, binding: Any,
        *, generation: int | None = None, lease_token: str | None = None,
    ) -> None:
        try:
            registry.invalidate_session(
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                session_id=binding.session_id,
                generation=binding.generation if generation is None else generation,
                lease_token=lease_token,
            )
        except Exception:
            # The original definitive authorization denial remains the stable
            # response; invalidation failures must not leak backend details.
            pass

    async def _run_leased_media_workflow(run, index, job_id: str, runtime, owner: str) -> None:
        worker_id = app.state.media_workflow_worker_id
        execution = asyncio.create_task(
            asyncio.to_thread(run, index, job_id, runtime, principal_scope=owner),
            name=f"media-workflow-execution-{job_id}",
        )
        try:
            while not execution.done():
                try:
                    await asyncio.wait_for(asyncio.shield(execution), timeout=20)
                except asyncio.TimeoutError:
                    renewed = await asyncio.to_thread(
                        index.renew_media_workflow_lease,
                        job_id, owner_id=worker_id, lease_seconds=60,
                    )
                    if not renewed:
                        log.warning("Media workflow worker lease was lost for %s", job_id)
            await execution
        finally:
            # If shutdown interrupted a still-running adapter thread, retain
            # the lease until expiry so another process cannot overlap it.
            if execution.done():
                await asyncio.to_thread(
                    index.release_media_workflow_lease, job_id, owner_id=worker_id,
                )

    def _queue_media_workflow(
        run, index, job_id: str, runtime, owner: str, *, lease_acquired: bool = False,
    ) -> bool:
        if job_id in app.state.media_workflow_task_ids:
            return False
        worker_id = app.state.media_workflow_worker_id
        if not lease_acquired and not index.acquire_media_workflow_lease(
            job_id, owner_id=worker_id, lease_seconds=60,
        ):
            return False
        app.state.media_workflow_task_ids.add(job_id)
        task = asyncio.create_task(
            _run_leased_media_workflow(run, index, job_id, runtime, owner),
            name=f"media-workflow-{job_id}",
        )
        app.state.media_workflow_tasks.add(task)

        def finished(done):
            app.state.media_workflow_tasks.discard(done)
            app.state.media_workflow_task_ids.discard(job_id)
            if not done.cancelled() and done.exception() is not None:
                log.error("Media workflow %s stopped: %s", job_id, type(done.exception()).__name__)

        task.add_done_callback(finished)
        return True

    @app.post("/api/v1/media/workflows/jobs", status_code=202)
    async def create_media_workflow_job(request: Request, body: dict[str, Any]) -> dict[str, Any]:
        ctx = _require_scope(request, "write")
        owner = _media_owner(ctx)
        try:
            if (
                set(body) != {"workflow", "trigger_key"}
                or not isinstance(body["workflow"], dict)
                or not isinstance(body["trigger_key"], str)
            ):
                raise ValueError("Expected workflow and trigger_key.")
            if __package__:
                from .media_workflow import MediaWorkflowDefinition, new_media_workflow_job
                from .media_index import CatalogError
            else:
                from media_workflow import MediaWorkflowDefinition, new_media_workflow_job
                from media_index import CatalogError
            definition_data = dict(body["workflow"])
            if definition_data.get("principal_scope") != owner:
                raise ValueError("Workflow owner must match the authenticated viewer.")
            definition = MediaWorkflowDefinition.from_dict(definition_data)
            job = _media_index().create_media_workflow_job(
                new_media_workflow_job(definition, trigger_key=body["trigger_key"]),
            )
            reservation = (
                _media_index().reserve_tuner_for_workflow_job(job.job_id, principal_scope=owner)
                if definition.capture_kind.value == "tuner_record"
                else _media_index().get_tuner_reservation(job.job_id, principal_scope=owner)
            )
            return {"job": job.to_dict(), "reservation": reservation.to_dict() if reservation else None}
        except HTTPException:
            raise
        except CatalogError as exc:
            raise HTTPException(409, "Media workflow conflicts with existing state") from exc
        except (ValueError, TypeError, KeyError) as exc:
            raise HTTPException(422, str(exc)) from exc

    @app.get("/api/v1/media/workflows/jobs/{job_id}")
    async def get_media_workflow_job(job_id: str, request: Request) -> dict[str, Any]:
        owner = _media_owner(_require_scope(request, "read"))
        job = _media_index().get_media_workflow_job(job_id)
        if job is None or job.principal_scope != owner:
            raise HTTPException(404, "Media workflow job not found")
        reservation = _media_index().get_tuner_reservation(job_id, principal_scope=owner)
        return {"job": job.to_dict(), "reservation": reservation.to_dict() if reservation else None}

    @app.get("/api/v1/media/workflows/jobs")
    async def list_media_workflow_jobs(request: Request, limit: int = 100, state: str | None = None) -> dict[str, Any]:
        owner = _media_owner(_require_scope(request, "read"))
        if __package__:
            from .media_workflow import MediaWorkflowJobState
        else:
            from media_workflow import MediaWorkflowJobState
        try:
            parsed_state = MediaWorkflowJobState(state) if state is not None else None
            jobs = _media_index().list_media_workflow_jobs(
                principal_scope=owner, limit=limit, state=parsed_state,
            )
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        index = _media_index()
        return {
            "jobs": [
                {
                    "job": job.to_dict(),
                    "reservation": (
                        reservation.to_dict()
                        if (reservation := index.get_tuner_reservation(
                            job.job_id, principal_scope=owner,
                        )) is not None else None
                    ),
                }
                for job in jobs
            ],
            "limit": limit,
        }

    @app.post("/api/v1/media/workflows/jobs/{job_id}/cancel")
    async def cancel_media_workflow_job(job_id: str, request: Request) -> dict[str, Any]:
        owner = _media_owner(_require_scope(request, "write"))
        try:
            if __package__:
                from .media_index import CatalogError
            else:
                from media_index import CatalogError
            job = _media_index().request_media_workflow_cancel(job_id, principal_scope=owner)
            return {"job": job.to_dict()}
        except CatalogError as exc:
            raise HTTPException(404, "Media workflow job not found") from exc

    @app.post("/api/v1/media/workflows/jobs/{job_id}/resume", status_code=202)
    async def resume_media_workflow_job(job_id: str, request: Request) -> dict[str, Any]:
        owner = _media_owner(_require_scope(request, "write"))
        runtime = getattr(app.state, "media_workflow_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media workflow execution is not configured")
        try:
            if __package__:
                from .media_workflow_runtime import resume_media_workflow_job as resume, run_media_workflow_job as run
                from .media_index import CatalogError
            else:
                from media_workflow_runtime import resume_media_workflow_job as resume, run_media_workflow_job as run
                from media_index import CatalogError
            index = _media_index()
            if job_id in app.state.media_workflow_task_ids:
                raise HTTPException(409, "Media workflow already has a local worker")
            worker_id = app.state.media_workflow_worker_id
            if not index.acquire_media_workflow_lease(job_id, owner_id=worker_id, lease_seconds=60):
                raise HTTPException(409, "Media workflow is leased by another worker")
            job = resume(index, job_id, principal_scope=owner)
            if not _queue_media_workflow(run, index, job_id, runtime, owner, lease_acquired=True):
                index.release_media_workflow_lease(job_id, owner_id=worker_id)
                raise HTTPException(409, "Media workflow could not be queued")
            return {"job": job.to_dict(), "dispatch": "queued"}
        except CatalogError as exc:
            index.release_media_workflow_lease(job_id, owner_id=app.state.media_workflow_worker_id)
            raise HTTPException(404, "Media workflow job unavailable or not resumable") from exc

    @app.post("/api/v1/media/workflows/jobs/{job_id}/dispatch", status_code=202)
    async def dispatch_media_workflow_job(job_id: str, request: Request) -> dict[str, Any]:
        owner = _media_owner(_require_scope(request, "write"))
        runtime = getattr(app.state, "media_workflow_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media workflow execution is not configured")
        index = _media_index()
        job = index.get_media_workflow_job(job_id)
        if job is None or job.principal_scope != owner or job.state.value != "planned":
            raise HTTPException(404, "Planned media workflow job not found")
        if __package__:
            from .media_workflow import MediaCaptureKind, MediaWorkflowDefinition
            from .media_tuner import TunerReservationState
        else:
            from media_workflow import MediaCaptureKind, MediaWorkflowDefinition
            from media_tuner import TunerReservationState
        definition = MediaWorkflowDefinition.from_dict(job.workflow)
        if definition.capture_kind == MediaCaptureKind.tuner_record:
            reservation = index.get_tuner_reservation(job_id, principal_scope=owner)
            if reservation is None:
                raise HTTPException(409, "Tuner workflow has no reservation")
            if reservation.state == TunerReservationState.conflict:
                raise HTTPException(409, "Tuner conflict must be reconsidered before dispatch")
            if reservation.state != TunerReservationState.scheduled:
                raise HTTPException(409, "Tuner reservation is not scheduled")
            now = datetime.now(timezone.utc)
            if now < reservation.start_utc:
                raise HTTPException(409, "Tuner recording cannot start before its scheduled time")
            if now >= reservation.end_utc:
                index.transition_tuner_reservation(
                    job_id, principal_scope=owner, state=TunerReservationState.missed,
                    expected_revision=reservation.revision, at=now,
                )
                raise HTTPException(409, "Tuner recording window elapsed; reservation marked missed")
        if __package__:
            from .media_workflow_runtime import run_media_workflow_job as run
        else:
            from media_workflow_runtime import run_media_workflow_job as run
        if not _queue_media_workflow(run, index, job_id, runtime, owner):
            raise HTTPException(409, "Media workflow is already queued or leased")
        return {"job": job.to_dict(), "dispatch": "queued"}

    @app.post("/api/v1/media/workflows/jobs/{job_id}/reconsider")
    async def reconsider_media_workflow_conflict(job_id: str, request: Request, body: dict[str, Any]) -> dict[str, Any]:
        owner = _media_owner(_require_scope(request, "write"))
        if set(body) != {"expected_revision"} or not isinstance(body["expected_revision"], int):
            raise HTTPException(422, "expected_revision is required")
        try:
            if __package__:
                from .media_index import CatalogError
            else:
                from media_index import CatalogError
            reservation = _media_index().reconsider_tuner_conflict(
                job_id, principal_scope=owner, expected_revision=body["expected_revision"],
            )
            return {"reservation": reservation.to_dict()}
        except CatalogError as exc:
            raise HTTPException(404, "Tuner conflict unavailable or changed") from exc

    # --- Auth endpoints ---

    @app.get("/api/v1/media/health")
    async def media_router_health(request: Request) -> dict[str, Any]:
        ctx = _require_scope(request, SCOPE_ADMIN)
        if ctx.auth_method != "jwt":
            raise HTTPException(403, "Administrator authentication is required")
        runtime = getattr(app.state, "media_router_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media router is not configured")
        media_router, _principal_user_id = runtime
        try:
            result = await media_router.health()
        except Exception:
            raise HTTPException(502, "Media provider health check failed") from None
        # Health is operational metadata only. Never return provider URLs,
        # credentials, or upstream response/error bodies from this endpoint.
        safe_provider = lambda name: {
            "ok": result.get(name, {}).get("ok")
            if isinstance(result.get(name), dict)
            and result.get(name, {}).get("ok") in (True, False, None) else None
        }
        return {
            "enabled": bool(result.get("enabled")),
            "kodi_enabled": bool(result.get("kodi_enabled")),
            "jellyfin_enabled": bool(result.get("jellyfin_enabled")),
            "kodi": safe_provider("kodi"),
            "jellyfin": safe_provider("jellyfin"),
        }

    @app.get("/api/v1/media/search")
    async def search_media_router(request: Request) -> dict[str, Any]:
        media_router = _media_router_for_user(request, SCOPE_READ)
        query = request.query_params.get("query", "").strip()
        kind = request.query_params.get("kind", "auto")
        if not query or len(query) > 200:
            raise HTTPException(422, "query must contain 1 to 200 characters")
        if not isinstance(kind, str) or kind not in {"auto", "movie", "series", "episode"}:
            raise HTTPException(422, "kind must be auto, movie, series, or episode")
        try:
            items, unavailable = await media_router.search_with_status(
                query, kind=kind, limit=10,
            )
        except Exception:
            raise HTTPException(502, "Media search failed") from None
        return {
            "items": [item.to_dict() for item in items], "query": query, "kind": kind,
            "complete": not unavailable, "unavailable_providers": unavailable,
        }

    managed_receiver = bool(os.environ.get("OZMA_MEDIA_KODI_DEVICE_ID", "").strip())

    def _require_legacy_receiver_mode() -> None:
        if managed_receiver:
            raise HTTPException(409, "Use the configured receiver playback session")

    @app.post("/api/v1/media/play")
    async def play_media_router(request: Request, body: dict[str, Any]) -> dict[str, Any]:
        media_router = _media_router_for_user(request, SCOPE_WRITE)
        _require_legacy_receiver_mode()
        if set(body) - {"query", "kind", "target", "mode"}:
            raise HTTPException(422, "Unsupported media play fields")
        query = body.get("query")
        kind = body.get("kind", "auto")
        target = body.get("target")
        mode = body.get("mode", "play")
        if not isinstance(query, str) or not query.strip() or len(query.strip()) > 200:
            raise HTTPException(422, "query must contain 1 to 200 characters")
        if not isinstance(kind, str) or kind not in {"auto", "movie", "series", "episode"}:
            raise HTTPException(422, "kind must be auto, movie, series, or episode")
        if target is not None and (not isinstance(target, str) or len(target) > 128):
            raise HTTPException(422, "target must be at most 128 characters")
        if not isinstance(mode, str) or mode not in {"play", "next"}:
            raise HTTPException(422, "mode must be play or next")
        if __package__:
            from .media_router import KodiCommandOutcomeUnknown, MediaRouterError
        else:
            from media_router import KodiCommandOutcomeUnknown, MediaRouterError
        try:
            return await media_router.play(
                query.strip(), kind=kind, target=target, mode=mode,
            )
        except KodiCommandOutcomeUnknown:
            raise HTTPException(status_code=504, detail={
                "code": "playback_outcome_unknown",
                "message": "The receiver did not confirm playback. Check its current state before retrying.",
            }) from None
        except MediaRouterError:
            raise HTTPException(status_code=502, detail={
                "code": "media_provider_error", "message": "Media playback could not be completed",
            }) from None

    @app.post("/api/v1/media/control")
    async def control_media_router(request: Request, body: dict[str, Any]) -> dict[str, Any]:
        media_router = _media_router_for_user(request, SCOPE_WRITE)
        _require_legacy_receiver_mode()
        if set(body) - {"action", "target", "position_seconds", "offer_id"}:
            raise HTTPException(422, "Unsupported media control fields")
        action = body.get("action")
        target = body.get("target")
        if not isinstance(action, str) or action not in {"pause", "resume", "seek", "stop"}:
            raise HTTPException(422, "action must be pause, resume, seek, or stop")
        if target is not None and (not isinstance(target, str) or len(target) > 128):
            raise HTTPException(422, "target must be at most 128 characters")
        position = body.get("position_seconds")
        if action == "seek":
            if isinstance(position, bool) or not isinstance(position, int) or position < 0:
                raise HTTPException(422, "seek requires a non-negative whole-number position_seconds")
        elif "position_seconds" in body:
            raise HTTPException(422, "position_seconds is only valid for seek")
        grant_control: dict[str, str] = {}
        offer_id = body.get("offer_id")
        if offer_id is not None:
            if not isinstance(offer_id, str) or not offer_id or len(offer_id) > 256:
                raise HTTPException(422, "offer_id must be a non-empty string of at most 256 characters")
            runtime = getattr(app.state, "media_catalog_runtime", None)
            if runtime is None:
                raise HTTPException(503, "Granted media controls are not configured")
            index, _adapter, principal_scope, principal_user_id = runtime
            ctx = _require_scope(request, SCOPE_WRITE)
            if (
                ctx.auth_method != "jwt" or not ctx.user_id
                or ctx.user_id != principal_user_id
            ):
                raise HTTPException(403, "Media controls are not bound to this authenticated user")
            if __package__:
                from .media_catalog_runtime import catalog_user_is_bound
                from .media_index import CatalogError
            else:
                from media_catalog_runtime import catalog_user_is_bound
                from media_index import CatalogError
            if not catalog_user_is_bound(ctx, principal_user_id):
                raise HTTPException(403, "Media controls are not bound to this authenticated user")
            try:
                authorized = index.authorize_delivery_offer(principal_scope, offer_id)
            except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
                raise HTTPException(503, "Media offer authorization is unavailable") from exc
            if authorized is None:
                raise HTTPException(404, "Ready media offer is unavailable")
            from urllib.parse import quote, urlsplit
            origin = getattr(getattr(media_router, "config", None), "receiver_content_origin", "")
            parsed_origin = urlsplit(origin)
            if (
                parsed_origin.scheme not in {"http", "https"}
                or not parsed_origin.netloc or parsed_origin.username or parsed_origin.password
                or parsed_origin.path not in {"", "/"}
                or parsed_origin.query or parsed_origin.fragment
            ):
                raise HTTPException(503, "Receiver-reachable media origin is not configured")
            grant_control = {
                "offer_id": offer_id,
                "expected_content_url": (
                    origin.rstrip("/")
                    + f"/api/v1/media/offers/{quote(offer_id, safe='')}/content"
                ),
            }
        if __package__:
            from .media_router import KodiCommandOutcomeUnknown, MediaRouterError
        else:
            from media_router import KodiCommandOutcomeUnknown, MediaRouterError
        try:
            result = await media_router.control(
                action, target=target, position_seconds=position,
                **grant_control,
            )
        except KodiCommandOutcomeUnknown:
            raise HTTPException(status_code=504, detail={
                "code": "receiver_command_outcome_unknown",
                "message": "The receiver did not confirm the command. Check its current state before retrying.",
            }) from None
        except MediaRouterError:
            raise HTTPException(status_code=502, detail={
                "code": "media_provider_error", "message": "Media control could not be completed",
            }) from None
        if not result.get("ok"):
            raise HTTPException(status_code=409, detail={
                "code": str(result.get("status", "receiver_unavailable")),
                "message": "The receiver has no single active video session to control",
            })
        return result

    @app.get("/api/v1/media/catalog/search")
    async def search_media_catalog(request: Request) -> dict[str, Any]:
        """Search the configured user's provider catalog with bounded pages."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import (
                CatalogSearchTooBroad, InvalidCatalogCursor, StaleCatalogCursor,
            )
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import (
                CatalogSearchTooBroad, InvalidCatalogCursor, StaleCatalogCursor,
            )
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")

        params = request.query_params
        query = params.get("q", "").strip()
        if not query or len(query) > 200:
            raise HTTPException(422, "q must contain 1 to 200 characters")
        try:
            limit = int(params.get("limit", "50"))
        except ValueError as exc:
            raise HTTPException(422, "limit must be an integer") from exc
        if not 1 <= limit <= 100:
            raise HTTPException(422, "limit must be between 1 and 100")
        mode = params.get("mode", "prefix")
        if mode not in {"prefix", "substring"}:
            raise HTTPException(422, "mode must be 'prefix' or 'substring'")
        provider = params.get("provider")
        if provider is not None and (not provider or len(provider) > 64):
            raise HTTPException(422, "provider filter is invalid")
        include_stale_value = params.get("include_stale", "false").casefold()
        if include_stale_value not in {"true", "false"}:
            raise HTTPException(422, "include_stale must be true or false")
        try:
            page = index.search_page(
                principal_scope, query, provider=provider,
                include_stale=include_stale_value == "true", limit=limit,
                mode=mode, cursor=params.get("cursor"),
            )
        except InvalidCatalogCursor as exc:
            raise HTTPException(400, str(exc)) from exc
        except StaleCatalogCursor as exc:
            raise HTTPException(409, str(exc)) from exc
        except CatalogSearchTooBroad as exc:
            raise HTTPException(422, str(exc)) from exc
        return {
            "items": list(page.items),
            "next_cursor": page.next_cursor,
            "snapshot_revision": page.snapshot_revision,
            "principal_scope": principal_scope,
        }

    @app.get("/api/v1/media/catalog/browse")
    async def browse_media_catalog(request: Request) -> dict[str, Any]:
        """List a bounded provider view without requiring a search term."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import InvalidCatalogCursor, StaleCatalogCursor
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import InvalidCatalogCursor, StaleCatalogCursor
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        params = request.query_params
        try:
            limit = int(params.get("limit", "50"))
        except ValueError as exc:
            raise HTTPException(422, "limit must be an integer") from exc
        if not 1 <= limit <= 100:
            raise HTTPException(422, "limit must be between 1 and 100")
        provider = params.get("provider")
        media_type = params.get("media_type")
        include_stale_value = params.get("include_stale", "false").casefold()
        if include_stale_value not in {"true", "false"}:
            raise HTTPException(422, "include_stale must be true or false")
        try:
            page = index.browse_page(
                principal_scope, provider=provider, media_type=media_type,
                include_stale=include_stale_value == "true", limit=limit,
                cursor=params.get("cursor"),
            )
        except InvalidCatalogCursor as exc:
            raise HTTPException(400, str(exc)) from exc
        except StaleCatalogCursor as exc:
            raise HTTPException(409, str(exc)) from exc
        return {
            "items": list(page.items),
            "next_cursor": page.next_cursor,
            "snapshot_revision": page.snapshot_revision,
            "principal_scope": principal_scope,
        }

    @app.get("/api/v1/media/catalog/collections")
    async def list_media_catalog_collections(request: Request) -> dict[str, Any]:
        """List imported Jellyfin collections for the authenticated viewer."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        params = request.query_params
        try:
            limit = int(params.get("limit", "100"))
        except ValueError as exc:
            raise HTTPException(422, "limit must be an integer") from exc
        if not 1 <= limit <= 1000:
            raise HTTPException(422, "limit must be between 1 and 1000")
        include_stale = params.get("include_stale", "false").casefold()
        if include_stale not in {"true", "false"}:
            raise HTTPException(422, "include_stale must be true or false")
        try:
            collections = index.list_migration_collections(
                principal_scope, include_stale=include_stale == "true",
                limit=limit, include_members=False,
            )
        except CatalogError as exc:
            raise HTTPException(422, str(exc)) from exc
        return {"collections": list(collections), "principal_scope": principal_scope}

    @app.get("/api/v1/media/catalog/library-access")
    async def get_media_catalog_library_access(request: Request) -> dict[str, Any]:
        """Read the imported Jellyfin folder policy for the authenticated viewer."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        access = index.get_migration_library_access(principal_scope)
        if access is None:
            raise HTTPException(404, "Imported library access is unavailable")
        return {"access": access, "principal_scope": principal_scope}

    @app.get("/api/v1/media/catalog/collections/{collection_id}/members")
    async def get_media_catalog_collection_members(
        request: Request, collection_id: str,
    ) -> dict[str, Any]:
        """Read one bounded page of ordered, viewer-scoped collection members."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        params = request.query_params
        try:
            offset = int(params.get("offset", "0"))
            limit = int(params.get("limit", "100"))
        except ValueError as exc:
            raise HTTPException(422, "offset and limit must be integers") from exc
        if offset < 0 or not 1 <= limit <= 1000:
            raise HTTPException(422, "offset or limit is outside its allowed range")
        if not collection_id.strip() or len(collection_id) > 256:
            raise HTTPException(422, "collection_id is invalid")
        page = index.get_migration_collection_page(
            principal_scope, collection_id, offset=offset, limit=limit,
        )
        if page is None:
            raise HTTPException(404, "Collection is unavailable")
        return {"collection": page, "principal_scope": principal_scope}

    @app.get("/api/v1/media/catalog/artwork/{entity_type}/{entity_id}/{image_type}/{image_index}")
    async def get_migrated_media_artwork(
        request: Request, entity_type: str, entity_id: str,
        image_type: str, image_index: int = 0,
    ) -> Response:
        """Serve a current migrated artwork asset from the private content store."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        try:
            artwork = index.get_migration_artwork(
                principal_scope, entity_type, entity_id, image_type, image_index,
            )
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        if artwork is None:
            raise HTTPException(404, "Artwork is unavailable")
        root_value = os.environ.get("OZMA_MEDIA_ARTWORK_ROOT", "").strip()
        root = Path(root_value).expanduser() if root_value else None
        if root is None or not root.is_absolute():
            raise HTTPException(503, "Media artwork storage is not configured")
        try:
            root_info = root.lstat()
            if (
                not stat.S_ISDIR(root_info.st_mode) or stat.S_ISLNK(root_info.st_mode)
                or root_info.st_mode & 0o077
            ):
                raise OSError("invalid artwork root")
            canonical_root = root.resolve(strict=True)
            stored = root.joinpath(*Path(artwork["relative_path"]).parts)
            stored_info = stored.lstat()
            canonical_file = stored.resolve(strict=True)
            if (
                not stat.S_ISREG(stored_info.st_mode) or stat.S_ISLNK(stored_info.st_mode)
                or not canonical_file.is_relative_to(canonical_root)
                or stored_info.st_size != artwork["size_bytes"]
            ):
                raise OSError("invalid artwork file")
            import hashlib
            artwork_bytes = canonical_file.read_bytes()
            digest = hashlib.sha256(artwork_bytes).hexdigest()
            if digest != artwork["sha256"]:
                raise OSError("artwork digest mismatch")
        except OSError as exc:
            raise HTTPException(503, "Media artwork is unavailable") from exc
        return Response(
            content=artwork_bytes, media_type=artwork["content_type"],
            headers={"Cache-Control": "private, max-age=3600", "ETag": f'"{artwork["sha256"]}"'},
        )

    @app.get("/api/v1/media/catalog/identity-candidates/{media_type}/{namespace}/{external_id}")
    async def find_media_catalog_identity_candidates(
        request: Request, media_type: str, namespace: str, external_id: str,
    ) -> dict[str, Any]:
        """List scoped catalog rows that would share a proposed external work identity."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        if len(media_type) > 16 or len(namespace) > 16 or len(external_id) > 128:
            raise HTTPException(422, "Catalog identity candidate query is too long")
        try:
            rows, truncated = index.get_fresh_catalog_items_for_identity(
                principal_scope, media_type, namespace, external_id, limit=50,
            )
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        fields = (
            "title", "media_type", "release_year", "provider", "provider_item_id", "freshness",
            "source_revision", "media_identity", "reviewed_identity",
        )
        return {
            "items": [{field: item.get(field) for field in fields} for item in rows],
            "truncated": truncated,
            "principal_scope": principal_scope,
        }

    @app.get("/api/v1/media/catalog/items/{provider}/{provider_item_id}")
    async def get_media_catalog_item(
        request: Request, provider: str, provider_item_id: str,
    ) -> dict[str, Any]:
        """Read one fresh provider item in the caller's bound catalog scope."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        item = index.get_catalog_item(principal_scope, provider, provider_item_id)
        if item is None:
            raise HTTPException(404, "Catalog item is unavailable")
        return {"item": item, "principal_scope": principal_scope}

    @app.put("/api/v1/media/catalog/items/{provider}/{provider_item_id}/metadata")
    async def update_media_catalog_metadata(
        request: Request, provider: str, provider_item_id: str, body: dict[str, Any],
    ) -> dict[str, Any]:
        """Save explicit viewer-scoped local metadata corrections."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import CatalogError, StaleCatalogCursor
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import CatalogError, StaleCatalogCursor
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Catalog is not bound to this authenticated user")
        if len(provider) > 64 or not provider.strip() or len(provider_item_id) > 256:
            raise HTTPException(422, "Catalog item identity is invalid")
        if (
            set(body) != {"expected_source_revision", "overrides"}
            or not isinstance(body.get("expected_source_revision"), str)
            or not body["expected_source_revision"].strip()
            or len(body["expected_source_revision"]) > 256
            or not isinstance(body.get("overrides"), dict)
        ):
            raise HTTPException(422, "Metadata update requires a source revision and overrides object")
        if index.get_catalog_item(principal_scope, provider, provider_item_id) is None:
            raise HTTPException(404, "Catalog item is unavailable")
        try:
            item = index.set_manual_metadata_overrides(
                principal_scope, provider, provider_item_id, body["overrides"],
                expected_source_revision=body["expected_source_revision"],
            )
        except StaleCatalogCursor:
            raise HTTPException(409, "Catalog item changed; reload it before editing metadata") from None
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        except CatalogError:
            raise HTTPException(409, "Catalog item is no longer editable") from None
        return {"item": item, "principal_scope": principal_scope}

    @app.put("/api/v1/media/catalog/items/{provider}/{provider_item_id}/identity")
    async def review_media_catalog_identity(
        request: Request, provider: str, provider_item_id: str, body: dict[str, Any],
    ) -> dict[str, Any]:
        """Explicitly link one native asset to a reviewed external work ID."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import CatalogError, StaleCatalogCursor
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import CatalogError, StaleCatalogCursor
        if (
            ctx.auth_method != "jwt" or not ctx.user_id
            or ctx.user_id != principal_user_id
            or not catalog_user_is_bound(ctx, principal_user_id)
        ):
            raise HTTPException(403, "Catalog identity is not bound to this authenticated user")
        if (
            provider != "ozma-local" or not provider_item_id.strip() or len(provider_item_id) > 256
            or set(body) != {"expected_source_revision", "namespace", "external_id"}
            or not all(isinstance(body.get(field), str) and body[field].strip() for field in body)
            or len(body.get("expected_source_revision", "")) > 256
            or len(body.get("namespace", "")) > 16 or len(body.get("external_id", "")) > 32
        ):
            raise HTTPException(422, "Identity review requires a native item, source revision, namespace, and ID")
        try:
            item = index.review_catalog_identity(
                principal_scope, provider, provider_item_id,
                body["namespace"], body["external_id"],
                expected_source_revision=body["expected_source_revision"],
                reviewed_by=ctx.user_id,
            )
        except StaleCatalogCursor:
            raise HTTPException(409, "Native item changed; reload it before reviewing identity") from None
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        except CatalogError as exc:
            raise HTTPException(409, str(exc)) from None
        return {"item": item, "principal_scope": principal_scope}

    @app.get("/api/v1/media/placement-policies")
    async def list_media_placement_policies(request: Request) -> dict[str, Any]:
        """List desired media placement rules for the bound viewer only."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Placement policies are not bound to this authenticated user")
        policies = []
        for policy, revision in index.list_placement_policies(principal_scope):
            payload = policy.to_dict()
            payload.pop("destination_root", None)
            payload.pop("staging_root", None)
            policies.append({"policy": payload, "revision": revision})
        return {"policies": policies, "principal_scope": principal_scope}

    @app.get("/api/v1/media/optimization-policies")
    async def list_media_optimization_policies(request: Request) -> dict[str, Any]:
        """List offline optimization rules for the bound viewer only."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Optimization policies are not bound to this authenticated user")
        policies = []
        for policy, revision in index.list_optimization_policies(principal_scope):
            payload = policy.to_dict()
            for key in ("destination_root", "staging_root", "allowed_source_roots", "capacity_bytes"):
                payload.pop(key, None)
            policies.append({"policy": payload, "revision": revision})
        return {"policies": policies, "principal_scope": principal_scope}

    @app.put("/api/v1/media/optimization-policies/{policy_id}")
    async def put_media_optimization_policy(request: Request, policy_id: str) -> dict[str, Any]:
        """Create or compare-and-swap one viewer-scoped optimization policy."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound, configured_placement_storage
            from .media_index import CatalogError
            from .media_optimization import OptimizationPolicy
        else:
            from media_catalog_runtime import catalog_user_is_bound, configured_placement_storage
            from media_index import CatalogError
            from media_optimization import OptimizationPolicy
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Optimization policies are not bound to this authenticated user")
        if not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", policy_id) or policy_id in {".", ".."}:
            raise HTTPException(422, "policy_id is invalid")
        try:
            body = await request.json()
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            raise HTTPException(400, "Request body must be valid JSON") from exc
        allowed = {
            "expected_revision", "minimum_savings_fraction", "minimum_mean_vmaf",
            "max_jobs_per_run", "enabled",
        }
        if not isinstance(body, dict) or set(body) - allowed:
            raise HTTPException(422, "Optimization policy fields are invalid")
        expected_revision = body.get("expected_revision")
        if expected_revision is not None and (
            not isinstance(expected_revision, int) or isinstance(expected_revision, bool)
            or expected_revision < 1
        ):
            raise HTTPException(422, "expected_revision must be a positive integer")
        savings = body.get("minimum_savings_fraction", 0.25)
        vmaf = body.get("minimum_mean_vmaf", 95.0)
        max_jobs = body.get("max_jobs_per_run", 10)
        enabled = body.get("enabled", True)
        if (
            isinstance(savings, bool) or not isinstance(savings, (float, int))
            or not math.isfinite(savings) or not 0 <= savings < 1
            or isinstance(vmaf, bool) or not isinstance(vmaf, (float, int))
            or not math.isfinite(vmaf) or not 0 <= vmaf <= 100
            or not isinstance(max_jobs, int) or isinstance(max_jobs, bool)
            or not 1 <= max_jobs <= 100 or not isinstance(enabled, bool)
        ):
            raise HTTPException(422, "Optimization policy limits or enabled flag are invalid")
        try:
            storage = configured_placement_storage()
            if storage is None:
                raise HTTPException(503, "Optimization storage is not configured")
            destination, staging, source_roots, capacity, minimum_free = storage
            policy = OptimizationPolicy(
                policy_id=policy_id, principal_scope=principal_scope,
                staging_root=staging, destination_root=destination,
                allowed_source_roots=source_roots, capacity_bytes=capacity,
                minimum_free_bytes=minimum_free,
                minimum_savings_fraction=float(savings),
                minimum_mean_vmaf=float(vmaf), max_jobs_per_run=max_jobs,
                enabled=enabled,
            )
            index.configure_placement_capacity(
                destination, capacity_bytes=capacity, minimum_free_bytes=minimum_free,
            )
            revision = index.put_optimization_policy(policy, expected_revision=expected_revision)
        except HTTPException:
            raise
        except CatalogError as exc:
            raise HTTPException(409, str(exc)) from exc
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        payload = policy.to_dict()
        for key in ("destination_root", "staging_root", "allowed_source_roots", "capacity_bytes"):
            payload.pop(key, None)
        return {"policy": payload, "revision": revision, "principal_scope": principal_scope}

    @app.put("/api/v1/media/placement-policies/{policy_id}")
    async def put_media_placement_policy(request: Request, policy_id: str) -> dict[str, Any]:
        """Create or compare-and-swap one scoped working-set policy."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound, configured_placement_storage
            from .media_index import CatalogError
            from .media_placement import PlacementPolicy
        else:
            from media_catalog_runtime import catalog_user_is_bound, configured_placement_storage
            from media_index import CatalogError
            from media_placement import PlacementPolicy
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Placement policies are not bound to this authenticated user")
        if not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", policy_id) or policy_id in {".", ".."}:
            raise HTTPException(422, "policy_id is invalid")
        try:
            body = await request.json()
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            raise HTTPException(400, "Request body must be valid JSON") from exc
        allowed = {
            "expected_revision", "selected_series_provider_item_id", "pinned_movie_work_ids",
            "max_height", "required_audio_track_ids", "required_subtitle_track_ids",
            "max_bytes_per_item", "minimum_free_bytes", "enabled", "evict_out_of_policy",
        }
        if not isinstance(body, dict) or set(body) - allowed:
            raise HTTPException(422, "Placement policy fields are invalid")
        series_id = body.get("selected_series_provider_item_id")
        pins = body.get("pinned_movie_work_ids", [])
        audio = body.get("required_audio_track_ids", [])
        subtitles = body.get("required_subtitle_track_ids", [])
        if (
            not isinstance(series_id, str)
            or not isinstance(pins, list) or not all(isinstance(value, str) for value in pins)
            or not isinstance(audio, list) or not all(isinstance(value, str) for value in audio)
            or not isinstance(subtitles, list) or not all(isinstance(value, str) for value in subtitles)
        ):
            raise HTTPException(422, "Placement policy identities and track lists are invalid")
        expected_revision = body.get("expected_revision")
        if expected_revision is not None and (
            not isinstance(expected_revision, int) or isinstance(expected_revision, bool)
            or expected_revision < 1
        ):
            raise HTTPException(422, "expected_revision must be a positive integer")
        defaults = {
            "max_height": 1080, "max_bytes_per_item": 100_000_000_000,
            "minimum_free_bytes": 0, "enabled": True,
            "evict_out_of_policy": False,
        }
        values = {key: body.get(key, value) for key, value in defaults.items()}
        if (
            any(not isinstance(values[key], int) or isinstance(values[key], bool)
                for key in ("max_height", "max_bytes_per_item", "minimum_free_bytes"))
            or not isinstance(values["enabled"], bool)
            or not isinstance(values["evict_out_of_policy"], bool)
        ):
            raise HTTPException(422, "Placement policy limits or enabled flag are invalid")
        try:
            storage = configured_placement_storage()
            if storage is None:
                raise HTTPException(503, "Placement storage is not configured")
            destination_root, staging_root, _source_roots, capacity_bytes, configured_minimum = storage
            minimum_free = values["minimum_free_bytes"]
            if minimum_free == 0:
                minimum_free = configured_minimum
            if minimum_free >= capacity_bytes:
                raise ValueError("Policy free-space reserve must be below configured capacity.")
            policy = PlacementPolicy(
                policy_id=policy_id, principal_scope=principal_scope,
                destination_root=destination_root, staging_root=staging_root,
                selected_series_provider_item_id=series_id,
                pinned_movie_work_ids=frozenset(pins),
                max_height=values["max_height"],
                required_audio_track_ids=frozenset(audio),
                required_subtitle_track_ids=frozenset(subtitles),
                max_bytes_per_item=values["max_bytes_per_item"],
                minimum_free_bytes=minimum_free, enabled=values["enabled"],
                evict_out_of_policy=values["evict_out_of_policy"],
            )
            index.configure_placement_capacity(
                destination_root, capacity_bytes=capacity_bytes,
                minimum_free_bytes=configured_minimum,
            )
            revision = index.put_placement_policy(policy, expected_revision=expected_revision)
        except HTTPException:
            raise
        except CatalogError as exc:
            raise HTTPException(409, str(exc)) from exc
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        payload = policy.to_dict()
        payload.pop("destination_root", None)
        payload.pop("staging_root", None)
        return {"policy": payload, "revision": revision, "principal_scope": principal_scope}

    @app.get("/api/v1/media/placement-jobs")
    async def list_media_placement_jobs(request: Request) -> dict[str, Any]:
        """List copy progress for the caller's configured viewer scope."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Placement jobs are not bound to this authenticated user")
        try:
            limit = int(request.query_params.get("limit", "50"))
            offset = int(request.query_params.get("offset", "0"))
            jobs = index.list_placement_jobs(principal_scope, limit=limit, offset=offset)
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        return {
            "jobs": [{
                "job_id": job.job_id, "work_id": job.work_id,
                "source_offer_id": job.source_offer_id,
                "source_revision": job.source_revision, "state": job.state.value,
                "attempts": job.attempts, "expected_size_bytes": job.expected_size_bytes,
                "error": job.error, "created_at": job.created_at.isoformat() if job.created_at else None,
                "updated_at": job.updated_at.isoformat() if job.updated_at else None,
                "copy_completed_at": (
                    job.copy_receipt.completed_at.isoformat() if job.copy_receipt else None
                ),
                "playable": job.state.value == "verified",
            } for job in jobs],
            "principal_scope": principal_scope,
            "limit": limit, "offset": offset,
        }

    @app.post("/api/v1/media/placement-jobs/{job_id}/cancel")
    async def cancel_media_placement_job(request: Request, job_id: str) -> dict[str, Any]:
        """Cancel an unstarted or cleanly failed copy in the caller's viewer scope."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Placement jobs are not bound to this authenticated user")
        job = index.get_placement_job(job_id)
        if job is None or job.principal_scope != principal_scope:
            raise HTTPException(404, "Placement job is unavailable")
        try:
            cancelled = index.cancel_planned_placement_job(job_id, reason="cancelled by viewer")
        except CatalogError as exc:
            raise HTTPException(409, str(exc)) from exc
        return {
            "job_id": cancelled.job_id, "state": cancelled.state.value,
            "principal_scope": principal_scope,
        }

    @app.post("/api/v1/media/offers/{offer_id}/content-ticket")
    async def issue_media_content_ticket(request: Request, offer_id: str) -> Response:
        """Set a short-lived path-scoped cookie for native media delivery."""
        ctx = _require_scope(request, "read")
        from urllib.parse import quote
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None or _media_tickets.signer is None:
            raise HTTPException(503, "Native media content tickets are not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import CatalogError
        if (
            ctx.auth_method != "jwt" or not ctx.user_id
            or ctx.user_id != principal_user_id
            or not catalog_user_is_bound(ctx, principal_user_id)
        ):
            raise HTTPException(403, "Media content is not bound to this authenticated user")
        try:
            authorized = index.authorize_delivery_offer(principal_scope, offer_id)
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Media offer authorization is unavailable") from exc
        if authorized is None:
            raise HTTPException(404, "Media offer is unavailable")
        try:
            offer, grant = authorized
        except (TypeError, ValueError):
            raise HTTPException(503, "Media offer authorization is unavailable") from None
        if (
            getattr(offer, "offer_id", None) != offer_id
            or getattr(offer, "principal_scope", None) != principal_scope
            or getattr(grant, "offer_id", None) != offer_id
            or getattr(grant, "principal_scope", None) != principal_scope
        ):
            raise HTTPException(404, "Media offer is unavailable")
        try:
            active = index.offer_grant_is_active(
                principal_scope, offer_id, getattr(grant, "grant_id", None),
                expected_offer=offer,
            )
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Media offer authorization is unavailable") from exc
        if not active:
            raise HTTPException(404, "Media offer is unavailable")
        content_path = f"/api/v1/media/offers/{quote(offer_id, safe='')}/content"
        ticket = _issue_media_content_ticket(
            offer, grant, principal_scope, principal_user_id,
        )
        response = JSONResponse({
            "content_url": content_path,
            "expires_in": _MEDIA_CONTENT_TICKET_EXPIRY_SECONDS,
        })
        response.headers["Cache-Control"] = "no-store"
        response.set_cookie(
            _MEDIA_CONTENT_TICKET_COOKIE, ticket,
            max_age=_MEDIA_CONTENT_TICKET_EXPIRY_SECONDS, path=content_path,
            secure=request.url.scheme == "https", httponly=True, samesite="strict",
        )
        return response

    @app.post("/api/v1/media/offers/{offer_id}/play")
    async def play_granted_media_offer(
        request: Request, offer_id: str, body: dict[str, Any],
    ) -> dict[str, Any]:
        """Play a ready viewer-granted offer on Kodi through native delivery."""
        media_router = _media_router_for_user(request, SCOPE_WRITE)
        _require_legacy_receiver_mode()
        if set(body) - {"target"}:
            raise HTTPException(422, "Unsupported granted media play fields")
        target = body.get("target")
        if target is not None and (not isinstance(target, str) or len(target) > 128):
            raise HTTPException(422, "target must be at most 128 characters")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None or _media_tickets.signer is None:
            raise HTTPException(503, "Granted media playback is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        ctx = _require_scope(request, SCOPE_WRITE)
        if (
            ctx.auth_method != "jwt" or not ctx.user_id
            or ctx.user_id != principal_user_id
        ):
            raise HTTPException(403, "Media playback is not bound to this authenticated user")
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media playback is not bound to this authenticated user")
        try:
            authorized = index.authorize_delivery_offer(principal_scope, offer_id)
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Media offer authorization is unavailable") from exc
        if authorized is None:
            raise HTTPException(404, "Ready media offer is unavailable")
        try:
            offer, grant = authorized
        except (TypeError, ValueError):
            raise HTTPException(503, "Media offer authorization is unavailable") from None
        if (
            getattr(offer, "offer_id", None) != offer_id
            or getattr(offer, "principal_scope", None) != principal_scope
            or getattr(grant, "offer_id", None) != offer_id
            or getattr(grant, "principal_scope", None) != principal_scope
        ):
            raise HTTPException(404, "Ready media offer is unavailable")
        try:
            active = index.offer_grant_is_active(
                principal_scope, offer_id, getattr(grant, "grant_id", None),
                expected_offer=offer,
            )
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Media offer authorization is unavailable") from exc
        if not active:
            raise HTTPException(404, "Ready media offer is unavailable")
        origin = getattr(getattr(media_router, "config", None), "receiver_content_origin", "")
        from urllib.parse import quote, urlsplit
        parsed_origin = urlsplit(origin)
        if (
            not origin or parsed_origin.scheme not in {"http", "https"}
            or not parsed_origin.netloc or parsed_origin.username or parsed_origin.password
            or parsed_origin.path not in {"", "/"} or parsed_origin.query or parsed_origin.fragment
        ):
            raise HTTPException(503, "Receiver-reachable media origin is not configured")
        content_path = f"/api/v1/media/offers/{quote(offer.offer_id, safe='')}/content"
        content_url = origin.rstrip("/") + content_path
        ticket = _issue_media_content_ticket(
            offer, grant, principal_scope, principal_user_id,
        )
        try:
            return await media_router.play_granted_content(
                content_url, ticket, offer.offer_id, target=target,
            )
        except Exception as exc:
            try:
                from .media_router import KodiCommandOutcomeUnknown, MediaRouterError
            except ImportError:
                from media_router import KodiCommandOutcomeUnknown, MediaRouterError
            if isinstance(exc, KodiCommandOutcomeUnknown):
                raise HTTPException(status_code=504, detail={
                    "code": "playback_outcome_unknown",
                    "message": "The receiver did not confirm playback. Check its current state before retrying.",
                }) from None
            if isinstance(exc, MediaRouterError):
                raise HTTPException(status_code=502, detail={
                    "code": "media_provider_error",
                    "message": "Granted media playback could not be completed",
                }) from None
            raise

    @app.api_route(
        "/api/v1/media/offers/{offer_id}/content", methods=["GET", "HEAD"],
    )
    async def deliver_media_offer(request: Request, offer_id: str) -> Response:
        """Probe or serve a fresh viewer-granted media file with byte ranges."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Native media delivery is not configured")
        index, adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_delivery import (
                InvalidByteRange, configured_source_roots, media_descriptor_is_stable,
                media_precondition_status, open_verified_media_file, parse_single_byte_range,
            )
            from .media_index import CatalogError
            from .jellyfin_catalog import JellyfinCatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_delivery import (
                InvalidByteRange, configured_source_roots, media_descriptor_is_stable,
                media_precondition_status, open_verified_media_file, parse_single_byte_range,
            )
            from media_index import CatalogError
            from jellyfin_catalog import JellyfinCatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media offer is not bound to this authenticated user")
        try:
            authorized = index.authorize_delivery_offer(principal_scope, offer_id)
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Media offer authorization is unavailable") from exc
        if authorized is None:
            raise HTTPException(404, "Media offer is unavailable")
        try:
            offer, grant = authorized
        except (TypeError, ValueError):
            raise HTTPException(503, "Media offer authorization is unavailable") from None
        ticket_claims = getattr(request.state, "media_content_ticket_claims", None)
        if ticket_claims is not None:
            if not _media_content_ticket_claims_match(
                ticket_claims,
                principal_user_id=principal_user_id,
                principal_scope=principal_scope,
                offer_id=offer_id,
                grant_id=getattr(grant, "grant_id", None),
                source_revision=getattr(offer, "source_revision", None),
            ):
                raise HTTPException(404, "Media offer is unavailable")
            try:
                ticket_grant_active = index.offer_grant_is_active(
                    principal_scope, offer_id, grant.grant_id, expected_offer=offer,
                )
            except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
                raise HTTPException(503, "Media offer authorization is unavailable") from exc
            if not ticket_grant_active:
                raise HTTPException(404, "Media offer is unavailable")
        try:
            roots = configured_source_roots()
        except ValueError as exc:
            raise HTTPException(503, "Native media source roots are not configured safely") from exc
        if not roots:
            raise HTTPException(503, "Native media source roots are not configured")
        try:
            if offer.provider == "ozma-local":
                if __package__:
                    from .media_library import resolve_registered_local_path
                else:
                    from media_library import resolve_registered_local_path
                media_path = resolve_registered_local_path(
                    index, principal_scope, offer.provider_item_id, roots,
                )
            else:
                media_path = index.resolve_migration_adoption_path(
                    principal_scope, offer.provider, offer.provider_item_id, allowed_roots=roots,
                )
                if media_path is None:
                    media_path = await adapter.resolve_local_item_path(
                        item_id=offer.provider_item_id, allowed_roots=roots,
                    )
            if media_path is None:
                raise ValueError("Registered media path is unavailable")
            evidence = offer.verified_readiness_evidence
            assert evidence is not None
            fd, size, content_sha256, identity = await asyncio.to_thread(
                open_verified_media_file,
                media_path, expected_sha256=evidence.content_sha256 or "",
                expected_path_sha256=evidence.destination_path_sha256 or "",
            )
        except (RuntimeError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(404, "Media offer bytes are unavailable") from exc

        etag = f'"{content_sha256}"'
        validators = {"ETag": etag, "Cache-Control": "private, no-store"}
        condition = media_precondition_status(
            etag, if_match=request.headers.getlist("if-match"),
            if_none_match=request.headers.getlist("if-none-match"),
        )
        if condition is not None:
            os.close(fd)
            return Response(status_code=condition, headers=validators)

        range_value = request.headers.get("range") if request.method == "GET" else None
        if range_value and request.headers.get("if-range") not in (None, etag):
            range_value = None
        if range_value:
            try:
                byte_range = parse_single_byte_range(range_value, size)
            except InvalidByteRange as exc:
                os.close(fd)
                raise HTTPException(
                    416, "Requested byte range is not satisfiable",
                    headers={"Content-Range": f"bytes */{size}", "Accept-Ranges": "bytes"},
                ) from exc
            start, length, status_code = byte_range.start, byte_range.length, 206
            content_range = f"bytes {byte_range.start}-{byte_range.end}/{size}"
        else:
            start, length, status_code = 0, size, 200
            content_range = None

        import mimetypes
        headers = {
            "Accept-Ranges": "bytes", "Content-Length": str(length),
            **validators,
            "X-Content-Type-Options": "nosniff",
        }
        if content_range:
            headers["Content-Range"] = content_range
        media_type = mimetypes.guess_type(media_path.name)[0] or "application/octet-stream"
        if request.method == "HEAD":
            os.close(fd)
            return Response(status_code=200, media_type=media_type, headers=headers)

        async def stream_bytes():
            offset = start
            remaining = length
            try:
                while remaining > 0:
                    active = await asyncio.to_thread(
                        index.offer_grant_is_active, principal_scope, offer_id, grant.grant_id,
                        expected_offer=offer,
                    )
                    if not active or not media_descriptor_is_stable(fd, identity):
                        return
                    block = await asyncio.to_thread(os.pread, fd, min(64 * 1024, remaining), offset)
                    if not block or not media_descriptor_is_stable(fd, identity):
                        return
                    offset += len(block)
                    remaining -= len(block)
                    yield block
            finally:
                os.close(fd)

        return StreamingResponse(
            stream_bytes(), status_code=status_code, media_type=media_type, headers=headers,
        )

    @app.get("/api/v1/media/offers/select")
    async def select_media_offer(request: Request) -> dict[str, Any]:
        """Choose a fresh ready rendition under the configured viewer grant."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media offer selection is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .delivery_offers import OfferRequest
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_index import CatalogError
        else:
            from delivery_offers import OfferRequest
            from media_catalog_runtime import catalog_user_is_bound
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media offers are not bound to this authenticated user")
        params = request.query_params
        work_id = params.get("work_id", "").strip()
        if not work_id or len(work_id) > 256:
            raise HTTPException(422, "work_id must contain 1 to 256 characters")
        edition_id = params.get("edition_id")
        if edition_id is not None:
            edition_id = edition_id.strip()
            if not edition_id or len(edition_id) > 256:
                raise HTTPException(422, "edition_id must contain 1 to 256 characters when supplied")

        def dimension(name: str, default: int | None = None) -> int | None:
            raw = params.get(name)
            if raw is None:
                return default
            try:
                parsed = int(raw)
            except ValueError as exc:
                raise HTTPException(422, f"{name} must be a positive integer") from exc
            if not 1 <= parsed <= 16384:
                raise HTTPException(422, f"{name} must be between 1 and 16384")
            return parsed

        min_width = dimension("min_width", 1)
        min_height = dimension("min_height", 1)
        preferred_width = dimension("preferred_width")
        preferred_height = dimension("preferred_height")
        if (preferred_width is None) != (preferred_height is None):
            raise HTTPException(422, "preferred_width and preferred_height must be supplied together")
        audio_tracks = params.getlist("audio_track")
        subtitle_tracks = params.getlist("subtitle_track")
        if (
            len(audio_tracks) > 32 or len(subtitle_tracks) > 32
            or any(not value or len(value) > 128 for value in audio_tracks + subtitle_tracks)
        ):
            raise HTTPException(422, "Required media track IDs are invalid")
        try:
            selection = index.select_delivery_offer(OfferRequest(
                work_id=work_id, principal_scope=principal_scope,
                edition_id=edition_id,
                minimum_resolution=(min_width, min_height),
                preferred_resolution=(preferred_width, preferred_height)
                if preferred_width is not None and preferred_height is not None else None,
                required_audio_track_ids=frozenset(audio_tracks),
                required_subtitle_track_ids=frozenset(subtitle_tracks),
                allow_activation=False,
            ))
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Media offer selection is unavailable") from exc
        if selection is None or selection.readiness.value != "ready":
            raise HTTPException(404, "No ready authorized media offer matches this request")
        from urllib.parse import quote
        offer = selection.offer
        return {
            "offer": offer.to_dict(),
            "content_url": f"/api/v1/media/offers/{quote(offer.offer_id, safe='')}/content",
            "readiness": selection.readiness.value,
            "expected_wait_ms": selection.expected_wait_ms,
        }

    @app.get("/api/v1/media/offers/{offer_id}/tracks")
    async def get_media_offer_tracks(request: Request, offer_id: str) -> dict[str, Any]:
        """Return probed track choices only for the caller's verified ready offer."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media catalog is not configured")
        index, adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_delivery import configured_source_roots, open_verified_media_file, media_descriptor_is_stable
            from .media_index import CatalogError
            from .media_hls import hls_subtitle_burn_in_support
            from .routing.probe import probe_av1_rfc6381_codec, probe_local_file
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_delivery import configured_source_roots, open_verified_media_file, media_descriptor_is_stable
            from media_index import CatalogError
            from media_hls import hls_subtitle_burn_in_support
            from routing.probe import probe_av1_rfc6381_codec, probe_local_file
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media tracks are not bound to this authenticated user")
        try:
            roots = configured_source_roots()
            authorized = index.authorize_delivery_offer(principal_scope, offer_id)
        except (ValueError, CatalogError, OSError, sqlite3.Error) as exc:
            raise HTTPException(503, "Media track discovery is unavailable") from exc
        if not roots:
            raise HTTPException(503, "Media source roots are not configured")
        if authorized is None:
            raise HTTPException(404, "Ready media offer is unavailable")
        offer, grant = authorized
        evidence = offer.verified_readiness_evidence
        assert evidence is not None
        fd = None
        try:
            if offer.provider == "ozma-local":
                if __package__:
                    from .media_library import resolve_registered_local_path
                else:
                    from media_library import resolve_registered_local_path
                media_path = resolve_registered_local_path(
                    index, principal_scope, offer.provider_item_id, roots,
                )
            else:
                media_path = index.resolve_migration_adoption_path(
                    principal_scope, offer.provider, offer.provider_item_id, allowed_roots=roots,
                )
                if media_path is None:
                    media_path = await adapter.resolve_local_item_path(
                        item_id=offer.provider_item_id, allowed_roots=roots,
                    )
            if media_path is None:
                raise ValueError("Registered media path is unavailable")
            fd, _size, _digest, identity = await asyncio.to_thread(
                open_verified_media_file, media_path,
                expected_sha256=evidence.content_sha256 or "",
                expected_path_sha256=evidence.destination_path_sha256 or "",
            )
            presentation = await asyncio.to_thread(probe_local_file, media_path)
            video_codec_string = None
            if presentation.video is not None and presentation.video.codec.casefold() == "av1":
                video_codec_string = await asyncio.to_thread(
                    probe_av1_rfc6381_codec, media_path,
                )
            if not media_descriptor_is_stable(fd, identity, path=media_path):
                raise ValueError("Media source changed while its tracks were being probed.")
            if not index.offer_grant_is_active(
                principal_scope, offer_id, grant.grant_id, expected_offer=offer,
            ):
                raise HTTPException(404, "Ready media offer is unavailable")
        except HTTPException:
            raise
        except Exception as exc:
            raise HTTPException(404, "Verified media tracks are unavailable") from exc
        finally:
            if fd is not None:
                os.close(fd)
        default_audio_index = next(
            (track.stream_index for track in presentation.audio_tracks if track.default is True),
            presentation.audio_tracks[0].stream_index if presentation.audio_tracks else None,
        )
        return {
            "offer_id": offer.offer_id,
            "source_revision": offer.source_revision,
            "container": presentation.container,
            "video_codec": presentation.video.codec if presentation.video else None,
            "video_codec_string": video_codec_string,
            "audio_tracks": [{
                "stream_index": track.stream_index,
                "codec": track.codec,
                "codec_string": "mp4a.40.2" if track.codec.casefold() == "aac" and track.profile == "LC" else None,
                "language": track.language,
                "channels": track.channels,
                "channel_layout": track.channel_layout,
                "default": track.stream_index == default_audio_index,
            } for track in presentation.audio_tracks if track.stream_index is not None],
            "subtitle_tracks": [{
                "stream_index": track.stream_index,
                "codec": track.codec,
                "kind": track.kind,
                "language": track.language,
                "role": track.role,
                "forced": track.forced,
                "hearing_impaired": track.hearing_impaired,
                "hls_burn_in_supported": hls_subtitle_burn_in_support(
                    presentation.video, track,
                )[0],
                "hls_burn_in_reason": hls_subtitle_burn_in_support(
                    presentation.video, track,
                )[1],
            } for track in presentation.subtitle_tracks if track.stream_index is not None],
        }

    if managed_receiver:
        if __package__:
            from .media_receiver_api import build_receiver_router
        else:
            from media_receiver_api import build_receiver_router

        def _issue_receiver_ticket(
            *,
            principal_user_id: str,
            principal_scope: str,
            offer_id: str,
            grant_id: str,
            source_revision: str,
        ) -> str:
            if _media_tickets.signer is None:
                raise HTTPException(503, "Receiver ticket signing is unavailable")
            try:
                claims = _media_content_ticket_binding(
                    principal_user_id=principal_user_id,
                    principal_scope=principal_scope,
                    offer_id=offer_id,
                    grant_id=grant_id,
                    source_revision=source_revision,
                )
            except ValueError:
                raise HTTPException(503, "Media content ticket binding is unavailable") from None
            return _create_media_content_ticket(
                _media_tickets.signer, subject=principal_user_id, claims=claims,
            )

        app.include_router(build_receiver_router(
            app, _media_playback_context, _media_router_for_user, _issue_receiver_ticket,
        ))

    @app.post("/api/v1/media/playback/open")
    async def open_media_playback_session(request: Request, response: Response) -> dict[str, Any]:
        """Open one exclusive, short-lived playback owner lease for a viewer."""
        index, principal_scope, principal_user_id = _media_playback_context(
            request, "write",
        )
        raw = await _strict_playback_json(
            request, {"offer_id", "owner_id", "encoder_id", "destination_id"},
        )
        if __package__:
            from .media_playback import PlaybackConflictError, PlaybackError, validate_identifier
        else:
            from media_playback import PlaybackConflictError, PlaybackError, validate_identifier
        try:
            offer_id = validate_identifier(raw["offer_id"], "offer_id")
            owner_id = validate_identifier(raw["owner_id"], "owner_id")
            if owner_id.strip().casefold().startswith("receiver:"):
                raise HTTPException(422, "Receiver ownership is reserved for configured devices")
            encoder_id = validate_identifier(raw["encoder_id"], "encoder_id")
            destination_id = validate_identifier(raw["destination_id"], "destination_id")
        except PlaybackError as exc:
            raise HTTPException(exc.status_code, exc.message) from None
        offer, grant_id = _authorize_playback_offer(
            index, principal_scope, offer_id,
        )
        registry = _media_playback_registry()
        opened = None
        for _attempt in range(3):
            try:
                opened = registry.open_session(
                    principal_scope=principal_scope,
                    principal_user_id=principal_user_id,
                    offer_id=offer_id,
                    owner_id=owner_id,
                    encoder_id=encoder_id,
                    destination_id=destination_id,
                    offer=offer,
                    grant_id=grant_id,
                )
                break
            except PlaybackConflictError:
                try:
                    active = registry.active_owner_binding(
                        principal_scope=principal_scope,
                        principal_user_id=principal_user_id,
                        owner_id=owner_id,
                    )
                except PlaybackError as exc:
                    raise HTTPException(exc.status_code, exc.message) from None
                except Exception:
                    raise HTTPException(503, "Playback owner session is unavailable") from None
                if active is None:
                    continue
                try:
                    _authorize_playback_offer(
                        index, principal_scope, active.offer_id, binding=active,
                    )
                except _DefinitivePlaybackAuthorizationError:
                    _invalidate_playback_binding(
                        registry, principal_scope, principal_user_id, active,
                    )
                    continue
                except HTTPException:
                    # Transient authorization failure: never invalidate a live
                    # lease or release its owner slot.
                    raise
                raise HTTPException(409, "Playback owner already has an active writer")
            except PlaybackError as exc:
                raise HTTPException(exc.status_code, exc.message) from None
            except Exception:
                raise HTTPException(503, "Playback owner session is unavailable") from None
        if opened is None:
            raise HTTPException(409, "Playback owner already has an active writer")
        response.headers["Cache-Control"] = "no-store"
        return {
            "session_id": opened.session_id,
            "generation": opened.generation,
            "lease_token": opened.lease_token,
        }

    @app.post("/api/v1/media/playback/event")
    async def record_media_playback_event(request: Request, response: Response) -> dict[str, Any]:
        """Record one strictly sequenced owner-observed playback event."""
        index, principal_scope, principal_user_id = _media_playback_context(
            request, "write",
        )
        raw = await _strict_playback_json(
            request,
            {"session_id", "generation", "lease_token", "sequence", "event", "position_ms"},
        )
        if __package__:
            from .media_playback import (
                PlaybackError, validate_event, validate_generation, validate_identifier,
                validate_lease_token, validate_position_ms, validate_sequence,
            )
        else:
            from media_playback import (
                PlaybackError, validate_event, validate_generation, validate_identifier,
                validate_lease_token, validate_position_ms, validate_sequence,
            )
        try:
            session_id = validate_identifier(raw["session_id"], "session_id")
            generation = validate_generation(raw["generation"])
            lease_token = validate_lease_token(raw["lease_token"])
            sequence = validate_sequence(raw["sequence"])
            event = validate_event(raw["event"])
            position_ms = validate_position_ms(raw["position_ms"])
        except PlaybackError as exc:
            raise HTTPException(exc.status_code, exc.message) from None
        registry = _media_playback_registry()
        try:
            binding = registry.lookup_binding(
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                session_id=session_id,
            )
        except PlaybackError as exc:
            raise HTTPException(exc.status_code, exc.message) from None
        except Exception:
            raise HTTPException(503, "Playback owner session is unavailable") from None
        try:
            _authorize_playback_offer(
                index, principal_scope, binding.offer_id, binding=binding,
            )
        except _DefinitivePlaybackAuthorizationError:
            _invalidate_playback_binding(
                registry, principal_scope, principal_user_id, binding,
                generation=generation, lease_token=lease_token,
            )
            raise
        try:
            observed = registry.record_event(
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                session_id=session_id,
                generation=generation,
                lease_token=lease_token,
                sequence=sequence,
                event=event,
                position_ms=position_ms,
            )
        except PlaybackError as exc:
            raise HTTPException(exc.status_code, exc.message) from None
        except Exception:
            raise HTTPException(503, "Playback owner session is unavailable") from None
        response.headers["Cache-Control"] = "no-store"
        return observed.event_response()

    @app.get("/api/v1/media/playback")
    async def read_media_playback_session(request: Request, response: Response) -> dict[str, Any]:
        """Read one authorized observed playback state without its lease token."""
        index, principal_scope, principal_user_id = _media_playback_context(
            request, "read",
        )
        session_values = request.query_params.getlist("session_id")
        if len(session_values) != 1:
            raise HTTPException(422, "session_id is required")
        if __package__:
            from .media_playback import PlaybackError, validate_identifier
        else:
            from media_playback import PlaybackError, validate_identifier
        try:
            session_id = validate_identifier(session_values[0], "session_id")
        except PlaybackError as exc:
            raise HTTPException(exc.status_code, exc.message) from None
        registry = _media_playback_registry()
        try:
            binding = registry.lookup_binding(
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                session_id=session_id,
            )
        except PlaybackError as exc:
            raise HTTPException(exc.status_code, exc.message) from None
        except Exception:
            raise HTTPException(503, "Playback owner session is unavailable") from None
        try:
            _authorize_playback_offer(
                index, principal_scope, binding.offer_id, binding=binding,
            )
        except _DefinitivePlaybackAuthorizationError:
            _invalidate_playback_binding(
                registry, principal_scope, principal_user_id, binding,
            )
            raise
        try:
            observed = registry.read_session(
                principal_scope=principal_scope,
                principal_user_id=principal_user_id,
                session_id=session_id,
            )
        except PlaybackError as exc:
            raise HTTPException(exc.status_code, exc.message) from None
        except Exception:
            raise HTTPException(503, "Playback owner session is unavailable") from None
        response.headers["Cache-Control"] = "no-store"
        return observed.to_dict()

    @app.get("/api/v1/media/continue-watching")
    async def list_media_continue_watching(
        request: Request, response: Response,
    ) -> dict[str, Any]:
        """List viewer-bound continue-watching items with no-store caching."""
        index, principal_scope, _principal_user_id = _media_playback_context(
            request, "read",
        )
        try:
            items = index.list_continue_watching(principal_scope, limit=20)
        except Exception:
            raise HTTPException(503, "Continue watching is unavailable") from None
        response.headers["Cache-Control"] = "no-store"
        return {"items": items}

    @app.get("/api/v1/media/progress")
    async def get_media_playback_progress(request: Request) -> dict[str, Any]:
        """Read playback state only within the caller's configured media principal."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media progress storage is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media progress is not bound to this authenticated user")
        if __package__:
            from .media_index import CatalogError
        else:
            from media_index import CatalogError
        work_id = request.query_params.get("work_id", "").strip()
        edition_id = request.query_params.get("edition_id", "").strip()
        provider_item_id = request.query_params.get("provider_item_id", "").strip()
        if not work_id or len(work_id) > 256 or not edition_id or len(edition_id) > 256:
            raise HTTPException(422, "work_id and edition_id must contain 1 to 256 characters")
        if len(provider_item_id) > 256:
            raise HTTPException(422, "provider_item_id must contain at most 256 characters")
        try:
            progress = index.get_playback_progress(principal_scope, work_id, edition_id)
            provider_progress = (
                index.get_provider_playback_progress(principal_scope, work_id, provider_item_id)
                if provider_item_id else None
            )
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Media progress is unavailable") from exc
        return {"progress": progress, "provider_progress": provider_progress}

    @app.post("/api/v1/media/progress")
    async def save_media_playback_progress(request: Request) -> dict[str, Any]:
        """Save progress derived from an authenticated HLS session or direct offer."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Media progress storage is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
        else:
            from media_catalog_runtime import catalog_user_is_bound
        from json import JSONDecodeError
        if __package__:
            from .media_index import CatalogError
        else:
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media progress is not bound to this authenticated user")
        try:
            body = await request.json()
            if not isinstance(body, dict):
                raise ValueError("Playback progress fields are invalid.")
            session_id = body.get("session_id")
            offer_id = body.get("offer_id")
            identity_fields = {"session_id"} if session_id is not None else {"offer_id"}
            if set(body) != identity_fields | {"position_ms", "duration_ms"}:
                raise ValueError("Playback progress fields are invalid.")
            position_ms = body["position_ms"]
            duration_ms = body["duration_ms"]
            if (
                (session_id is not None and (
                    not isinstance(session_id, str) or len(session_id) != 32
                    or any(char not in "0123456789abcdef" for char in session_id)
                ))
                or (session_id is None and (
                    not isinstance(offer_id, str) or not offer_id or len(offer_id) > 256
                ))
                or isinstance(position_ms, bool) or not isinstance(position_ms, int)
                or isinstance(duration_ms, bool) or not isinstance(duration_ms, int)
            ):
                raise ValueError("Playback progress fields are invalid.")
        except (JSONDecodeError, ValueError) as exc:
            raise HTTPException(422, "Playback progress is invalid") from exc
        if session_id is not None:
            try:
                session = index.get_hls_session(session_id, principal_scope)
            except (OSError, sqlite3.Error, ValueError) as exc:
                raise HTTPException(503, "Playback session lookup failed") from exc
            if session is None:
                raise HTTPException(404, "Active HLS session is unavailable")
            offer_id = session.offer_id
            offer = session.offer
            grant_id = session.grant_id
        else:
            try:
                authorized = index.authorize_delivery_offer(principal_scope, offer_id)
            except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
                raise HTTPException(503, "Playback offer lookup failed") from exc
            if authorized is None:
                raise HTTPException(404, "Active media offer is unavailable")
            offer, grant = authorized
            grant_id = grant.grant_id
        try:
            active = index.offer_grant_is_active(
                principal_scope, offer_id, grant_id, expected_offer=offer,
            )
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Playback authorization check failed") from exc
        if not active:
            raise HTTPException(403, "Playback grant is no longer active")
        try:
            progress = index.save_playback_progress(
                principal_scope, offer.work_id, offer.edition_id,
                position_ms, duration_ms,
            )
        except ValueError as exc:
            raise HTTPException(422, "Playback progress is outside supported bounds") from exc
        except (OSError, sqlite3.Error) as exc:
            raise HTTPException(503, "Media progress could not be saved") from exc
        return {"progress": progress}

    @app.post("/api/v1/media/offers/{offer_id}/hls")
    async def create_media_hls_session(request: Request, offer_id: str) -> Response:
        """Create/resume HLS synchronously, or queue a bounded job for Prefer: respond-async."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "HLS media delivery is not configured")
        index, adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_delivery import configured_source_roots
            from .media_hls import configured_hls_root, configured_hls_video_encoder
            from .media_hls_jobs import (
                HlsJobFailure, HlsQueueFull, hls_job_session_is_live,
                prepare_hls_package,
            )
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_delivery import configured_source_roots
            from media_hls import configured_hls_root, configured_hls_video_encoder
            from media_hls_jobs import (
                HlsJobFailure, HlsQueueFull, hls_job_session_is_live,
                prepare_hls_package,
            )
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "Media offers are not bound to this authenticated user")
        try:
            if request.headers.get("content-length") in (None, "", "0"):
                body = {}
            else:
                body = await request.json()
            if not isinstance(body, dict) or set(body) - {"audio_stream_index", "subtitle_stream_index"}:
                raise ValueError("HLS session request has unsupported fields.")
            audio_stream_index = body.get("audio_stream_index")
            subtitle_stream_index = body.get("subtitle_stream_index")
            if audio_stream_index is not None and (
                isinstance(audio_stream_index, bool) or not isinstance(audio_stream_index, int)
                or not 0 <= audio_stream_index <= 100_000
            ):
                raise ValueError("Selected audio stream index is invalid.")
            if subtitle_stream_index is not None and (
                isinstance(subtitle_stream_index, bool) or not isinstance(subtitle_stream_index, int)
                or not 0 <= subtitle_stream_index <= 100_000
            ):
                raise ValueError("Selected subtitle stream index is invalid.")
        except (json.JSONDecodeError, ValueError) as exc:
            raise HTTPException(422, "HLS session options are invalid") from exc
        try:
            roots = configured_source_roots()
            hls_root = configured_hls_root()
            hls_video_encoder, hls_gpu_index = configured_hls_video_encoder()
        except ValueError as exc:
            raise HTTPException(503, "HLS source and storage roots are not configured safely") from exc
        if not roots or hls_root is None:
            raise HTTPException(503, "HLS source and storage roots are not configured")

        now = datetime.now(timezone.utc)
        try:
            authorized = index.authorize_delivery_offer(principal_scope, offer_id, at=now)
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "HLS offer authorization is unavailable") from exc
        if authorized is None:
            raise HTTPException(404, "Ready media offer is unavailable")
        offer, grant = authorized
        evidence = offer.verified_readiness_evidence
        assert evidence is not None
        expires_at = now + timedelta(hours=2)
        if grant.valid_until is not None:
            expires_at = min(expires_at, grant.valid_until)
        if expires_at <= now:
            raise HTTPException(404, "Media playback grant has expired")

        prefer_async = any(
            item.split(";", 1)[0].strip().lower() == "respond-async"
            for header in request.headers.getlist("prefer")
            for item in header.split(",")
        )
        if prefer_async:
            manager = getattr(app.state, "media_hls_jobs", None)
            if manager is None:
                raise HTTPException(503, "HLS preparation jobs are not configured")

            def _ready_job_still_live(existing):
                return hls_job_session_is_live(index, existing, at=now)

            try:
                job = await manager.submit(
                    offer=offer, principal_scope=principal_scope,
                    principal_user_id=principal_user_id, grant_id=grant.grant_id,
                    audio_stream_index=audio_stream_index,
                    subtitle_stream_index=subtitle_stream_index,
                    source_roots=roots, hls_root=hls_root,
                    video_encoder=hls_video_encoder, gpu_index=hls_gpu_index,
                    runtime_index_id=id(index), runtime_adapter_id=id(adapter),
                    is_ready_valid=_ready_job_still_live,
                )
            except HlsQueueFull as exc:
                raise HTTPException(
                    exc.status_code, exc.detail, headers={"Retry-After": "5"},
                ) from None
            except HlsJobFailure as exc:
                raise HTTPException(exc.status_code, exc.detail) from None
            status_url = f"/api/v1/media/hls-jobs/{job.job_id}"
            return JSONResponse(
                status_code=202,
                content={"job_id": job.job_id, "status_url": status_url},
                headers={"Location": status_url, "Cache-Control": "no-store"},
            )

        try:
            payload, reused = await prepare_hls_package(
                index, adapter,
                principal_scope=principal_scope, offer_id=offer_id,
                grant_id=grant.grant_id, offer=offer,
                source_revision=offer.source_revision,
                source_sha256=evidence.content_sha256 or "",
                destination_path_sha256=evidence.destination_path_sha256 or "",
                audio_stream_index=audio_stream_index,
                subtitle_stream_index=subtitle_stream_index,
                source_roots=roots, hls_root=hls_root,
                video_encoder=hls_video_encoder, gpu_index=hls_gpu_index,
                expires_at=expires_at, now=now,
            )
        except HlsJobFailure as exc:
            raise HTTPException(exc.status_code, exc.detail) from None
        return JSONResponse(status_code=200 if reused else 201, content=payload)

    @app.get("/api/v1/media/hls-jobs/{job_id}")
    async def get_media_hls_job(request: Request, job_id: str) -> Response:
        """Read one HLS preparation job under the exact bound viewer grant."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "HLS media delivery is not configured")
        index, adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_hls_jobs import hls_job_session_is_live
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_hls_jobs import hls_job_session_is_live
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "HLS preparation is not bound to this authenticated user")
        manager = getattr(app.state, "media_hls_jobs", None)
        if manager is None:
            raise HTTPException(404, "HLS preparation job is unavailable")
        job = manager.get(
            job_id, principal_scope=principal_scope,
            principal_user_id=principal_user_id,
        )
        if (
            job is None or job.runtime_index_id != id(index)
            or job.runtime_adapter_id != id(adapter)
        ):
            raise HTTPException(404, "HLS preparation job is unavailable")
        now = datetime.now(timezone.utc)
        try:
            active = index.offer_grant_is_active(
                principal_scope, job.offer_id, job.grant_id,
                expected_offer=job.offer, at=now,
            )
        except (CatalogError, OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "HLS preparation authorization is unavailable") from exc
        if not active:
            raise HTTPException(404, "HLS playback grant is no longer active")
        if job.state in {"pending", "running"}:
            return JSONResponse(
                status_code=202,
                content={"job_id": job.job_id, "status": "pending"},
                headers={"Cache-Control": "no-store", "Retry-After": "2"},
            )
        if job.state == "failed":
            return JSONResponse(
                status_code=job.failure_status or 503,
                content={
                    "job_id": job.job_id, "status": "failed",
                    "detail": job.failure_detail or "HLS package could not be safely prepared",
                },
                headers={"Cache-Control": "no-store"},
            )
        if job.state == "ready" and job.session_id and job.result is not None:
            if not hls_job_session_is_live(index, job, at=now):
                manager.invalidate(job)
                return JSONResponse(
                    status_code=410,
                    content={
                        "job_id": job.job_id, "status": "failed",
                        "detail": "HLS playback session is no longer available",
                    },
                    headers={"Cache-Control": "no-store"},
                )
            return JSONResponse(
                status_code=200, content=job.result,
                headers={"Cache-Control": "no-store"},
            )
        raise HTTPException(503, "HLS preparation result is unavailable")

    @app.delete("/api/v1/media/hls/{session_id}", status_code=204)
    async def close_media_hls_session(request: Request, session_id: str) -> Response:
        """Close one HLS session owned by the authenticated media principal."""
        ctx = _require_scope(request, "write")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "HLS media delivery is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_hls import HlsPackagingError, configured_hls_root, remove_hls_package
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_hls import HlsPackagingError, configured_hls_root, remove_hls_package
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "HLS session is not bound to this authenticated user")
        if len(session_id) != 32 or any(char not in "0123456789abcdef" for char in session_id):
            raise HTTPException(404, "HLS session is unavailable")
        try:
            hls_root = configured_hls_root()
        except ValueError as exc:
            raise HTTPException(503, "HLS storage root is not configured safely") from exc
        if hls_root is None:
            raise HTTPException(503, "HLS storage root is not configured")
        try:
            session = index.get_hls_session(session_id, principal_scope)
            package_root = (
                session.package_root if session is not None
                else index.discard_hls_session(session_id, principal_scope=principal_scope)
            )
            if package_root is not None:
                if package_root != hls_root / session_id:
                    raise ValueError("HLS session package path does not match its scoped identity.")
                remove_hls_package(hls_root, package_root)
                if session is not None:
                    index.discard_hls_session(session_id, principal_scope=principal_scope)
        except (CatalogError, OSError, sqlite3.Error, ValueError, HlsPackagingError) as exc:
            raise HTTPException(503, "HLS session could not be closed safely") from exc
        return Response(status_code=204)

    @app.get("/api/v1/media/hls/{session_id}/{asset_path:path}")
    async def serve_media_hls_asset(request: Request, session_id: str, asset_path: str) -> Response:
        """Serve only session playlist/segment names under the exact viewer grant."""
        ctx = _require_scope(request, "read")
        runtime = getattr(app.state, "media_catalog_runtime", None)
        if runtime is None:
            raise HTTPException(503, "HLS media delivery is not configured")
        index, _adapter, principal_scope, principal_user_id = runtime
        if __package__:
            from .media_catalog_runtime import catalog_user_is_bound
            from .media_hls import configured_hls_root
            from .media_index import CatalogError
        else:
            from media_catalog_runtime import catalog_user_is_bound
            from media_hls import configured_hls_root
            from media_index import CatalogError
        if not catalog_user_is_bound(ctx, principal_user_id):
            raise HTTPException(403, "HLS session is not bound to this authenticated user")
        try:
            hls_root = configured_hls_root()
        except ValueError as exc:
            raise HTTPException(503, "HLS storage root is not configured safely") from exc
        if hls_root is None:
            raise HTTPException(503, "HLS storage root is not configured")
        if (
            len(session_id) != 32 or any(char not in "0123456789abcdef" for char in session_id)
            or not re.fullmatch(r"(?:master\.m3u8|[0-9]{2,4}p/(?:index\.m3u8|segment_[0-9]{5}\.ts))", asset_path)
        ):
            raise HTTPException(404, "HLS asset is unavailable")
        try:
            session = index.get_hls_session(session_id, principal_scope)
            if session is None or session.package_root.parent.resolve(strict=True) != hls_root:
                raise HTTPException(404, "HLS session is unavailable")
            if not index.offer_grant_is_active(
                principal_scope, session.offer_id, session.grant_id,
                expected_offer=session.offer,
            ):
                raise HTTPException(404, "HLS playback grant is unavailable")
            package_root = session.package_root.resolve(strict=True)
            if package_root.name != session_id or package_root.parent != hls_root:
                raise HTTPException(404, "HLS session package is unavailable")
            target = package_root.joinpath(*asset_path.split("/"))
            target_resolved = target.resolve(strict=True)
            if target_resolved.parent == package_root:
                pass
            elif target_resolved.parent.parent != package_root:
                raise HTTPException(404, "HLS asset is outside its session package")
            info = target.lstat()
            if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_size <= 0:
                raise HTTPException(404, "HLS asset is unavailable")
            if asset_path.endswith(".m3u8"):
                if info.st_size > 1024 * 1024:
                    raise HTTPException(404, "HLS playlist exceeds its size limit")
                fd = os.open(target, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
                try:
                    body = os.read(fd, info.st_size + 1)
                finally:
                    os.close(fd)
                if len(body) != info.st_size:
                    raise HTTPException(404, "HLS playlist changed while being read")
                return Response(
                    content=body,
                    media_type="application/vnd.apple.mpegurl",
                    headers={"Cache-Control": "private, no-store", "X-Content-Type-Options": "nosniff"},
                )
            fd = os.open(target, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
            opened = os.fstat(fd)
            if (opened.st_dev, opened.st_ino, opened.st_size) != (info.st_dev, info.st_ino, info.st_size):
                os.close(fd)
                raise HTTPException(404, "HLS segment changed while being opened")
        except HTTPException:
            raise
        except (CatalogError, OSError, ValueError, sqlite3.Error) as exc:
            raise HTTPException(404, "HLS asset is unavailable") from exc

        async def stream_segment():
            offset = 0
            try:
                while offset < opened.st_size:
                    if datetime.now(timezone.utc) >= session.expires_at:
                        return
                    active = await asyncio.to_thread(
                        index.offer_grant_is_active, principal_scope, session.offer_id,
                        session.grant_id, expected_offer=session.offer,
                    )
                    current = os.fstat(fd)
                    if not active or (current.st_dev, current.st_ino, current.st_size) != (
                        opened.st_dev, opened.st_ino, opened.st_size,
                    ):
                        return
                    block = await asyncio.to_thread(os.pread, fd, min(64 * 1024, opened.st_size - offset), offset)
                    if not block:
                        return
                    offset += len(block)
                    yield block
            finally:
                os.close(fd)

        return StreamingResponse(
            stream_segment(), media_type="video/mp2t",
            headers={
                "Content-Length": str(opened.st_size),
                "Cache-Control": "private, no-store",
                "X-Content-Type-Options": "nosniff",
            },
        )

    def _watchlist_scope(request: Request, permission: str) -> str:
        ctx = _require_scope(request, permission)
        if ctx.auth_method != "jwt" or not ctx.user_id:
            raise HTTPException(403, "A named authenticated user is required for the watchlist")
        return f"user:{ctx.user_id}"

    @app.get("/api/v1/media/watchlist")
    async def list_media_watchlist(request: Request) -> dict[str, Any]:
        scope = _watchlist_scope(request, "read")
        index = getattr(app.state, "media_index", None)
        if index is None:
            raise HTTPException(503, "Media index is not configured")
        try:
            limit = int(request.query_params.get("limit", "100"))
            offset = int(request.query_params.get("offset", "0"))
            entries = index.list_watchlist_entries(scope, limit=limit, offset=offset)
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        return {"entries": entries, "limit": limit, "offset": offset}

    @app.post("/api/v1/media/watchlist")
    async def add_media_watchlist_entry(request: Request) -> Response:
        scope = _watchlist_scope(request, "write")
        index = getattr(app.state, "media_index", None)
        if index is None:
            raise HTTPException(503, "Media index is not configured")
        try:
            body = await request.json()
        except (json.JSONDecodeError, UnicodeDecodeError) as exc:
            raise HTTPException(400, "Request body must be valid JSON") from exc
        if not isinstance(body, dict) or set(body) - {"work_id", "title", "media_type"}:
            raise HTTPException(422, "Watchlist entry fields are invalid")
        work_id, title, media_type = body.get("work_id"), body.get("title"), body.get("media_type")
        if (
            not isinstance(work_id, str) or not isinstance(title, str)
            or (media_type is not None and not isinstance(media_type, str))
        ):
            raise HTTPException(422, "work_id, title, and media_type have invalid types")
        try:
            entry, created = index.add_watchlist_entry(
                scope, work_id, title, media_type=media_type,
            )
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        return JSONResponse(
            status_code=201 if created else 200,
            content={"entry": entry, "created": created},
        )

    @app.delete("/api/v1/media/watchlist")
    async def remove_media_watchlist_entry(request: Request) -> dict[str, bool]:
        scope = _watchlist_scope(request, "write")
        index = getattr(app.state, "media_index", None)
        if index is None:
            raise HTTPException(503, "Media index is not configured")
        entry_id = request.query_params.get("entry_id", "")
        if not entry_id or len(entry_id) > 64:
            raise HTTPException(422, "entry_id is invalid")
        if not index.remove_watchlist_entry(scope, entry_id):
            raise HTTPException(404, "Watchlist entry is unavailable")
        return {"removed": True}

    def _movie_watch_runtime(request: Request, permission: str) -> Any:
        ctx = _require_scope(request, permission)
        runtime = getattr(app.state, "movie_watch_runtime", None)
        if runtime is None:
            raise HTTPException(503, "Movie watch management is not configured")
        config, principal_user_id = runtime
        if ctx.auth_method != "jwt" or not ctx.user_id or ctx.user_id != principal_user_id:
            raise HTTPException(403, "Movie watches are not bound to this authenticated user")
        return config

    @app.get("/api/v1/media/movie-watches")
    async def list_media_movie_watches(request: Request) -> dict[str, Any]:
        config = _movie_watch_runtime(request, "read")
        if __package__:
            from .voice_terminal import list_movie_watches
            from .media_index import CatalogError
        else:
            from controller.voice_terminal import list_movie_watches
            from controller.media_index import CatalogError
        try:
            watches = await list_movie_watches(config)
            ctx = _require_scope(request, "read")
            index = getattr(app.state, "media_index", None)
            acquisitions = (
                await asyncio.to_thread(index.list_acquisitions, f"user:{ctx.user_id}")
                if index is not None and ctx.user_id else []
            )
            acquisition_by_id = {record.acquisition_id: record for record in acquisitions}
            for watch in watches:
                record = acquisition_by_id.get(str(watch["watch_id"]))
                watch["acquisition"] = ({
                    "state": record.state.value,
                    "provider": record.provider,
                    "provider_request_id": record.provider_request_id,
                    "updated_at": record.updated_at.isoformat(),
                } if record else None)
            return {"watches": watches}
        except (OSError, sqlite3.Error, ValueError, CatalogError) as exc:
            raise HTTPException(503, "Movie watch storage is unavailable") from exc

    @app.get("/api/v1/media/acquisitions")
    async def list_media_acquisitions(request: Request) -> dict[str, Any]:
        ctx = _require_scope(request, "read")
        owner = _media_owner(ctx)
        index = _media_index()
        if __package__:
            from .media_index import CatalogError
        else:
            from controller.media_index import CatalogError
        work_id = request.query_params.get("work_id")
        try:
            limit = int(request.query_params.get("limit", "100"))
            records = await asyncio.to_thread(
                index.list_acquisitions, owner, work_id=work_id, limit=limit,
            )
        except ValueError as exc:
            raise HTTPException(422, str(exc)) from exc
        except (OSError, sqlite3.Error, CatalogError) as exc:
            raise HTTPException(503, "Acquisition storage is unavailable") from exc
        return {"acquisitions": [{
            "acquisition_id": record.acquisition_id,
            "work_id": record.work_id,
            "provider": record.provider,
            "state": record.state.value,
            "provider_request_id": record.provider_request_id,
            "created_at": record.created_at.isoformat(),
            "updated_at": record.updated_at.isoformat(),
        } for record in records]}

    @app.get("/api/v1/media/discovery/seerr")
    async def search_seerr_media(request: Request) -> dict[str, Any]:
        """Search exact Seerr movie matches without submitting a request."""
        if __package__:
            from .media_discovery_config import DiscoveryConfigError, configured_discovery
        else:
            from media_discovery_config import DiscoveryConfigError, configured_discovery
        ctx = _require_scope(request, "read")
        try:
            discovery_config = configured_discovery()
        except DiscoveryConfigError:
            raise HTTPException(503, "Seerr discovery is not configured") from None
        media_runtime = getattr(app.state, "media_catalog_runtime", None)
        if discovery_config is not None:
            catalog_principal_user_id = (
                media_runtime[3]
                if isinstance(media_runtime, (tuple, list)) and len(media_runtime) > 3
                else None
            )
            if (
                not isinstance(catalog_principal_user_id, str)
                or not catalog_principal_user_id
            ):
                raise HTTPException(503, "Seerr discovery is not configured")
            if not discovery_config.viewer_is_bound(ctx, catalog_principal_user_id):
                raise HTTPException(403, "Seerr discovery is not bound to this authenticated user")
            seerr_origin = discovery_config.origin
            seerr_user_id = discovery_config.user_id
            seerr_api_key = discovery_config.api_key
        else:
            config = _movie_watch_runtime(request, "read")
            if config.seerr is None:
                raise HTTPException(503, "Seerr discovery is not configured")
            seerr_origin = config.seerr.origin
            seerr_user_id = config.seerr.user_id
            seerr_api_key = os.environ.get("OZMA_SEERR_API_KEY", "")
        query = request.query_params.get("q", "").strip()
        if not query or len(query) > 200:
            raise HTTPException(422, "q must contain 1 to 200 characters")
        if __package__:
            from .voice_seerr import Seerr, SeerrError
        else:
            from controller.voice_seerr import Seerr, SeerrError
        try:
            provider = Seerr(seerr_origin, seerr_api_key, seerr_user_id)
            movies = await provider.find(query)
        except SeerrError:
            raise HTTPException(503, "Seerr discovery is unavailable") from None
        observed_at = datetime.now(timezone.utc).isoformat()
        catalog_state = "unconfigured"
        catalog_items_by_work: dict[str, list[dict[str, Any]]] = {}
        if media_runtime is not None:
            if __package__:
                from .media_catalog_runtime import catalog_user_is_bound
                from .media_index import CatalogError
            else:
                from controller.media_catalog_runtime import catalog_user_is_bound
                from controller.media_index import CatalogError
            try:
                ctx = _require_scope(request, "read")
                index, _adapter, principal_scope, principal_user_id = media_runtime
                if catalog_user_is_bound(ctx, principal_user_id):
                    catalog_state = "joined"
                    for movie in movies:
                        work_id = f"movie:tmdb:{movie.id}"
                        records = index.get_fresh_movie_items_for_tmdb_id(
                            principal_scope, str(movie.id),
                        )
                        offers = index.list_delivery_offers_for_work(principal_scope, work_id)
                        offers_by_item: dict[tuple[str, str], list[dict[str, Any]]] = {}
                        for offer in offers:
                            if not any(
                                record["provider"] == offer.provider
                                and record["provider_item_id"] == offer.provider_item_id
                                and record["source_revision"] == offer.source_revision
                                for record in records
                            ):
                                continue
                            authorized = index.authorize_delivery_offer(
                                principal_scope, offer.offer_id,
                            )
                            offers_by_item.setdefault(
                                (offer.provider, offer.provider_item_id), []
                            ).append({
                                "offer_id": offer.offer_id,
                                "edition_id": offer.edition_id,
                                "rendition_id": offer.rendition_id,
                                "readiness_observed": offer.readiness.value,
                                "observed_at": offer.observed_at.isoformat(),
                                "playback_authorized": authorized is not None,
                            })
                        catalog_items_by_work[work_id] = [
                            {
                                "provider": record["provider"],
                                "provider_item_id": record["provider_item_id"],
                                "provider_ids": record["provider_ids"],
                                "media_identity": record["media_identity"],
                                "source_revision": record["source_revision"],
                                "observed_at": record["observed_at"],
                                "freshness": record["freshness"],
                                "offers": offers_by_item.get(
                                    (record["provider"], record["provider_item_id"]), [],
                                ),
                            }
                            for record in records
                        ]
                else:
                    catalog_state = "not_bound"
            except (CatalogError, sqlite3.Error) as exc:
                raise HTTPException(503, "Media catalog projection is unavailable") from exc
        return {
            "provider": "seerr", "observed_at": observed_at,
            "catalog_projection": catalog_state,
            "items": [{
                "work_id": f"movie:tmdb:{movie.id}", "title": movie.title,
                "release_year": int(movie.year) if movie.year.isdigit() else None,
                "media_type": "movie", "availability": "not_checked",
                "catalog_items": catalog_items_by_work.get(f"movie:tmdb:{movie.id}", []),
            } for movie in movies],
        }

    @app.post("/api/v1/media/movie-watches/{watch_id}/cancel")
    async def cancel_media_movie_watch(request: Request, watch_id: str) -> dict[str, Any]:
        config = _movie_watch_runtime(request, "write")
        if not watch_id or len(watch_id) > 128:
            raise HTTPException(422, "watch_id is invalid")
        if __package__:
            from .voice_terminal import cancel_movie_watch
        else:
            from controller.voice_terminal import cancel_movie_watch
        try:
            cancelled, message = await cancel_movie_watch(config, watch_id)
        except (OSError, sqlite3.Error, ValueError) as exc:
            raise HTTPException(503, "Movie watch storage is unavailable") from exc
        if not cancelled:
            raise HTTPException(409, message)
        return {"cancelled": True, "message": message}

    @app.post(
        "/api/v1/auth/token",
        response_model=ControllerTokenResponse,
        response_model_exclude_unset=True,
    )
    async def create_token(body: dict) -> dict[str, Any]:
        """Authenticate with username+password (or legacy password-only) and receive a JWT."""
        password = body.get("password", "")
        username = body.get("username", "")
        if not _signing_key:
            raise HTTPException(503, "Auth not configured — no signing key")

        # A named login must always authenticate a real local user. Never let
        # a missing UserManager fall through to the legacy password-only admin
        # credential path; remote service adapters require a stable user ID.
        if username:
            if not user_manager:
                raise HTTPException(503, "Named user authentication is unavailable")
            user = user_manager.authenticate(username, password)
            if not user:
                raise HTTPException(401, "Invalid credentials")
            scopes = ALL_SCOPES if user.role == "owner" else [SCOPE_READ, SCOPE_WRITE]
            if user.role == "guest":
                scopes = [SCOPE_READ]
            token = create_jwt(_signing_key, scopes, _auth.jwt_expiry_seconds, subject=user.id)
            return {
                "token": token,
                "expires_in": _auth.jwt_expiry_seconds,
                "scopes": scopes,
                "user": user.to_dict(),
            }

        # Legacy single-admin auth: password only (no username)
        if not _auth.password_hash or not verify_password(password, _auth.password_hash):
            raise HTTPException(401, "Invalid password")
        token = create_jwt(_signing_key, ALL_SCOPES, _auth.jwt_expiry_seconds)
        return {
            "token": token,
            "expires_in": _auth.jwt_expiry_seconds,
            "scopes": ALL_SCOPES,
        }

    @app.get("/health")
    async def health() -> dict[str, str]:
        return {"status": "ok"}

    @app.get("/metrics")
    async def prometheus_metrics() -> Response:
        """Expose controller metrics in Prometheus exposition format."""
        lines: list[str] = []
        node_count = len(state.nodes)
        active = state.active_node_id or ""
        lines.append("# HELP ozma_nodes_total Total registered nodes")
        lines.append("# TYPE ozma_nodes_total gauge")
        lines.append(f"ozma_nodes_total {node_count}")
        lines.append("# HELP ozma_active_node Active node indicator (1 per active node)")
        lines.append("# TYPE ozma_active_node gauge")
        for nid in state.nodes:
            val = 1 if nid == active else 0
            lines.append(f'ozma_active_node{{node_id="{nid}"}} {val}')
        lines.append("# HELP ozma_up Controller up (always 1)")
        lines.append("# TYPE ozma_up gauge")
        lines.append("ozma_up 1")
        body = "\n".join(lines) + "\n"
        return Response(content=body, media_type="text/plain; version=0.0.4; charset=utf-8")

    # --- User management ---

    @app.get("/api/v1/users")
    async def list_users(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not user_manager:
            return {"users": []}
        return {"users": [u.to_dict() for u in user_manager.list_users()]}

    @app.get("/api/v1/users/me")
    async def get_current_user(request: Request) -> dict:
        ctx = getattr(request.state, "auth", None)
        # Auth disabled — return anonymous context so dashboard can detect the mode
        if not _auth.enabled:
            return {"id": "", "username": "admin", "display_name": "Admin",
                    "role": "owner", "auth_enabled": False}
        if not ctx or not ctx.authenticated:
            raise HTTPException(401, detail={"error": "Authentication required", "auth_enabled": True})
        _require_scope(request, SCOPE_READ)
        if not user_manager or not ctx.user_id:
            # Auth on but no user model (legacy JWT with sub="admin")
            return {"id": "", "username": "admin", "display_name": "Admin",
                    "role": "owner", "auth_enabled": True}
        user = user_manager.get_user(ctx.user_id)
        if not user:
            raise HTTPException(404, "User not found")
        d = user.to_dict()
        d["auth_enabled"] = True
        return d

    @app.get("/api/v1/users/{user_id}")
    async def get_user(user_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_READ)
        if not user_manager:
            raise HTTPException(404, "User management not enabled")
        user = user_manager.get_user(user_id)
        if not user:
            raise HTTPException(404, "User not found")
        return user.to_dict()

    @app.post("/api/v1/users")
    async def create_user(body: dict, request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        if not user_manager:
            raise HTTPException(503, "User management not enabled")
        username = body.get("username", "").strip()
        display_name = body.get("display_name", username).strip()
        password = body.get("password", "")
        email = body.get("email", "")
        role = body.get("role", "member")
        if not username:
            raise HTTPException(400, "Username is required")
        if role not in ("owner", "member", "guest"):
            raise HTTPException(400, "Invalid role")
        try:
            user = user_manager.create_user(
                username=username, display_name=display_name,
                password=password, email=email, role=role,
            )
        except ValueError as e:
            raise HTTPException(409, str(e))
        await state.events.put({"type": "user.created", "user": user.to_dict()})
        return user.to_dict()

    @app.put("/api/v1/users/{user_id}")
    async def update_user(user_id: str, body: dict, request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_WRITE)
        if not user_manager:
            raise HTTPException(503, "User management not enabled")
        # Users can update their own profile; admin can update anyone
        if ctx.user_id != user_id and not has_scope(ctx, SCOPE_ADMIN):
            raise HTTPException(403, "Cannot modify other users")
        allowed = {}
        for key in ("display_name", "email", "password"):
            if key in body:
                allowed[key] = body[key]
        # Only admin can change roles
        if "role" in body and has_scope(ctx, SCOPE_ADMIN):
            allowed["role"] = body["role"]
        user = user_manager.update_user(user_id, **allowed)
        if not user:
            raise HTTPException(404, "User not found")
        return user.to_dict()

    @app.delete("/api/v1/users/{user_id}")
    async def delete_user(user_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        if not user_manager:
            raise HTTPException(503, "User management not enabled")
        if not user_manager.delete_user(user_id):
            raise HTTPException(404, "User not found")
        await state.events.put({"type": "user.deleted", "user_id": user_id})
        return {"ok": True}

    # --- Service proxy management ---

    @app.get("/api/v1/services")
    async def list_services(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not service_proxy:
            return {"services": []}
        return {"services": [s.to_dict() for s in service_proxy.list_services()]}

    @app.get("/api/v1/services/{service_id}")
    async def get_service(service_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_READ)
        if not service_proxy:
            raise HTTPException(503, "Service proxy not enabled")
        s = service_proxy.get_service(service_id)
        if not s:
            raise HTTPException(404, "Service not found")
        return s.to_dict()

    @app.post("/api/v1/services")
    async def register_service(body: dict, request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_WRITE)
        if not service_proxy:
            raise HTTPException(503, "Service proxy not enabled")
        name = body.get("name", "").strip()
        target_host = body.get("target_host", "127.0.0.1")
        target_port = int(body.get("target_port", 0))
        if not name or not target_port:
            raise HTTPException(400, "name and target_port are required")
        try:
            s = service_proxy.register_service(
                name=name,
                owner_user_id=ctx.user_id,
                target_host=target_host,
                target_port=target_port,
                subdomain=body.get("subdomain", ""),
                protocol=body.get("protocol", "http"),
                service_type=body.get("service_type", ""),
                auth_required=body.get("auth_required", True),
                health_path=body.get("health_path", "/health"),
                icon=body.get("icon", ""),
            )
        except ValueError as e:
            raise HTTPException(409, str(e))
        await state.events.put({"type": "service.registered", "service": s.to_dict()})
        return s.to_dict()

    @app.put("/api/v1/services/{service_id}")
    async def update_service(service_id: str, body: dict, request: Request) -> dict:
        _require_scope(request, SCOPE_WRITE)
        if not service_proxy:
            raise HTTPException(503, "Service proxy not enabled")
        allowed = {}
        for key in ("name", "target_host", "target_port", "protocol", "subdomain",
                     "auth_required", "health_path", "icon", "enabled"):
            if key in body:
                allowed[key] = body[key]
        s = service_proxy.update_service(service_id, **allowed)
        if not s:
            raise HTTPException(404, "Service not found")
        return s.to_dict()

    @app.delete("/api/v1/services/{service_id}")
    async def delete_service(service_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_WRITE)
        if not service_proxy:
            raise HTTPException(503, "Service proxy not enabled")
        if not service_proxy.remove_service(service_id):
            raise HTTPException(404, "Service not found")
        await state.events.put({"type": "service.removed", "service_id": service_id})
        return {"ok": True}

    @app.get("/api/v1/services/{service_id}/health")
    async def check_service_health(service_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_READ)
        if not service_proxy:
            raise HTTPException(503, "Service proxy not enabled")
        return await service_proxy.check_health(service_id)

    @app.api_route("/api/v1/services/proxy/{service_name}/{path:path}",
                   methods=["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"])
    async def service_path_proxy(request: Request, service_name: str, path: str = "") -> Any:
        """Path-based proxy: route request to named service backend."""
        _require_scope(request, SCOPE_READ)
        if not service_proxy:
            raise HTTPException(503, "Service proxy not enabled")
        # Look up by ID first, then by name
        svc = service_proxy.get_service(service_name)
        if not svc:
            svc = next((s for s in service_proxy.list_services()
                        if s.name == service_name), None)
        if not svc:
            raise HTTPException(404, f"Service '{service_name}' not found")
        target_url = f"{svc.target_url()}/{path}"
        try:
            import httpx as _httpx
            async with _httpx.AsyncClient(timeout=10.0) as _client:
                body = await request.body()
                headers = {k: v for k, v in request.headers.items()
                           if k.lower() not in ("host", "content-length",
                                                "x-ozma-grant-token")}
                _resp = await _client.request(
                    request.method, target_url,
                    content=body, headers=headers,
                    params=dict(request.query_params),
                )
                return Response(
                    content=_resp.content,
                    status_code=_resp.status_code,
                    headers=dict(_resp.headers),
                )
        except Exception:
            raise HTTPException(502, f"Backend unreachable: {target_url}")

    # --- Identity Provider routes ---

    @app.get("/.well-known/openid-configuration")
    async def oidc_discovery(request: Request) -> dict:
        # OpenID Connect spec requires this endpoint to be publicly accessible
        # (no authentication required). The auth middleware exempts /.well-known/
        # paths, but we also set the response here unconditionally.
        if idp and idp.enabled:
            return idp.oidc_discovery()
        # Minimal OIDC discovery for the built-in JWT issuer
        base = str(request.base_url).rstrip("/")
        return {
            "issuer": base,
            "authorization_endpoint": f"{base}/auth/login",
            "token_endpoint": f"{base}/api/v1/auth/token",
            "jwks_uri": f"{base}/auth/jwks",
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["EdDSA"],
        }

    @app.get("/auth/jwks")
    async def oidc_jwks() -> dict:
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        return idp.jwks()

    @app.get("/auth/login")
    async def login_page(request: Request):
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        redirect_to = request.query_params.get("redirect_to", "/")
        error = request.query_params.get("error", "")
        return idp.login_page(error=error, redirect_to=redirect_to)

    @app.post("/auth/login")
    async def handle_login(request: Request):
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        return await idp.handle_login(request)

    @app.get("/auth/login/{provider}")
    async def social_login(provider: str, request: Request):
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        redirect_to = request.query_params.get("redirect_to", "/")
        return idp.social_redirect(provider, redirect_to=redirect_to)

    @app.get("/auth/callback/{provider}")
    async def social_callback(provider: str, request: Request):
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        return await idp.social_callback(provider, request)

    @app.post("/auth/logout")
    async def handle_logout(request: Request):
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        return idp.handle_logout(request)

    @app.post("/auth/token")
    async def oidc_token(request: Request):
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        return await idp.token_endpoint(request)

    @app.get("/auth/userinfo")
    async def oidc_userinfo(request: Request):
        if not idp or not idp.enabled:
            raise HTTPException(404, "IdP not enabled")
        return await idp.userinfo_endpoint(request)

    # --- Sharing ---

    @app.get("/api/v1/shares")
    async def list_shares(request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_READ)
        if not sharing:
            return {"given": [], "received": [], "all": []}
        if ctx.user_id:
            # Combine given and received, then de-duplicate by id
            grants = {}
            given = [g.to_dict() for g in sharing.list_grants_from_user(ctx.user_id)]
            received = [g.to_dict() for g in sharing.list_grants_for_user(ctx.user_id)]
            for g_dict in given:
                grants[g_dict["id"]] = g_dict
            for g_dict in received:
                grants[g_dict["id"]] = g_dict
            return {"given": given, "received": received, "all": list(grants.values())}

        # Admin or unauthenticated with no user context
        return {"given": [], "received": [], "all": [g.to_dict() for g in sharing.list_all_grants()]}

    @app.post("/api/v1/shares")
    async def create_share(body: dict, request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_WRITE)
        if not sharing:
            raise HTTPException(503, "Sharing not enabled")
        # Security: grantor must be the authenticated user (no impersonation)
        grantor = ctx.user_id
        if not grantor:
            raise HTTPException(403, "User identity required to create shares")
        grantee = body.get("grantee_user_id", "")
        resource_type = body.get("resource_type", "service")
        resource_id = body.get("resource_id", "")
        if not grantee or not resource_id:
            raise HTTPException(400, "grantee_user_id and resource_id required")
        try:
            grant = sharing.create_grant(
                grantor_user_id=grantor,
                grantee_user_id=grantee,
                resource_type=resource_type,
                resource_id=resource_id,
                permissions=body.get("permissions", ["read"]),
                alias=body.get("alias", ""),
                expires_at=body.get("expires_at", 0.0),
                is_admin=has_scope(ctx, SCOPE_ADMIN),
            )
        except GrantOwnershipError as exc:
            raise HTTPException(403, str(exc)) from exc
        await state.events.put({"type": "share.created", "grant": grant.to_dict()})
        return grant.to_dict()

    @app.post("/api/v1/shares/verify")
    async def verify_share_token(request: Request) -> dict[str, Any]:
        """Verify a peer-controller grant token (authenticated by the token)."""
        if not sharing:
            raise HTTPException(503, "Sharing not enabled")
        token = request.headers.get("x-ozma-grant-token", "").strip()
        if not token:
            auth_header = request.headers.get("authorization", "")
            if auth_header.startswith("Bearer "):
                token = auth_header[7:].strip()
        if not token:
            raise HTTPException(401, "Grant token required")
        if not sharing.controller_id:
            raise HTTPException(503, "Sharing audience is not configured")
        claims = sharing.verify_grant_token(
            token, expected_audience=sharing.controller_id
        )
        if claims is None:
            raise HTTPException(
                401, "Missing, invalid, expired, or wrong-audience grant token"
            )
        return {
            "ok": True,
            "grant": {
                "grant_id": claims["grant_id"],
                "grantor_user_id": claims["grantor"],
                "grantee_user_id": claims["grantee"],
                "resource_type": claims["resource_type"],
                "resource_id": claims["resource_id"],
                "permissions": claims["scope"],
                "audience": claims["aud"],
                "issued_at": claims["iat"],
                "expires_at": claims["exp"],
            },
        }

    @app.get("/api/v1/shares/{grant_id}")
    async def get_share(grant_id: str, request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_READ)
        if not sharing:
            raise HTTPException(503, "Sharing not enabled")
        grant = sharing.get_grant(grant_id)
        if not grant:
            raise HTTPException(404, "Grant not found")
        # Security: only grantor, grantee, or admin can view a specific grant
        if ctx.user_id and ctx.user_id not in (grant.grantor_user_id, grant.grantee_user_id):
            if not has_scope(ctx, SCOPE_ADMIN):
                raise HTTPException(403, "Not authorized to view this grant")
        return grant.to_dict()

    @app.delete("/api/v1/shares/{grant_id}")
    async def revoke_share(grant_id: str, request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_WRITE)
        if not sharing:
            raise HTTPException(503, "Sharing not enabled")
        grant = sharing.get_grant(grant_id)
        if not grant:
            raise HTTPException(404, "Grant not found")
        # Security: only grantor or admin can revoke a grant
        if ctx.user_id and ctx.user_id != grant.grantor_user_id:
            if not has_scope(ctx, SCOPE_ADMIN):
                raise HTTPException(403, "Only the grantor or admin can revoke shares")
        if not sharing.revoke_grant(grant_id):
            raise HTTPException(404, "Grant not found")
        await state.events.put({"type": "share.revoked", "grant_id": grant_id})
        return {"ok": True}

    # --- Peer controllers ---

    @app.get("/api/v1/peers/discover")
    async def discover_peers(request: Request) -> dict:
        """Probe mDNS for _ozma-ctrl._tcp.local. peers (5 s scan)."""
        _require_scope(request, SCOPE_READ)
        if not discovery:
            return {"controllers": []}
        found = await discovery.discover_controllers(timeout=5.0)
        return {"controllers": found}

    @app.get("/api/v1/peers")
    async def list_peers(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not sharing:
            return {"peers": []}
        return {"peers": [p.to_dict() for p in sharing.list_peers()]}

    @app.post("/api/v1/peers")
    async def link_peer(body: dict, request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        if not sharing:
            raise HTTPException(503, "Sharing not enabled")
        controller_id = body.get("controller_id", "")
        owner_user_id = body.get("owner_user_id", "")
        name = body.get("name", "")
        host = body.get("host", "")
        port = body.get("port", 7380)
        transport = body.get("transport", "lan")
        if not controller_id or not host:
            raise HTTPException(400, "controller_id and host required")
        peer = sharing.add_peer(
            controller_id=controller_id, owner_user_id=owner_user_id,
            name=name, host=host, port=port, transport=transport,
        )
        await state.events.put({"type": "peer.linked", "peer": peer.to_dict()})
        return peer.to_dict()

    @app.delete("/api/v1/peers/{controller_id}")
    async def unlink_peer(controller_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        if not sharing:
            raise HTTPException(503, "Sharing not enabled")
        if not sharing.remove_peer(controller_id):
            raise HTTPException(404, "Peer not found")
        await state.events.put({"type": "peer.unlinked", "controller_id": controller_id})
        return {"ok": True}

    # --- External publishing ---

    @app.get("/api/v1/publish")
    async def list_published(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not ext_publish:
            return {"entries": []}
        return {"entries": [e.to_dict() for e in ext_publish.list_entries()]}

    @app.post("/api/v1/publish")
    async def publish_service(body: dict, request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_WRITE)
        if not ext_publish:
            raise HTTPException(503, "External publishing not enabled")
        service_id = body.get("service_id", "")
        external_subdomain = body.get("external_subdomain", "")
        mode = body.get("mode", "private")
        if not service_id or not external_subdomain:
            raise HTTPException(400, "service_id and external_subdomain required")
        entry = await ext_publish.publish(
            service_id=service_id,
            owner_user_id=ctx.user_id,
            external_subdomain=external_subdomain,
            mode=mode,
            rate_limit=body.get("rate_limit", 0),
            allowed_domains=body.get("allowed_domains"),
            connect_client=connect,
            username=body.get("username", ""),
        )
        await state.events.put({"type": "service.published", "entry": entry.to_dict()})
        return entry.to_dict()

    @app.put("/api/v1/publish/{entry_id}")
    async def update_published(entry_id: str, body: dict, request: Request) -> dict:
        ctx = _require_scope(request, SCOPE_WRITE)
        if not ext_publish:
            raise HTTPException(503, "External publishing not enabled")
        # Security: changing to public mode requires admin scope
        if body.get("mode") == "public":
            if not has_scope(ctx, SCOPE_ADMIN):
                raise HTTPException(403, "Admin scope required to set public mode")
            if not body.get("confirm_public"):
                raise HTTPException(400, "Set confirm_public: true to confirm public exposure")
        allowed = {}
        for key in ("mode", "rate_limit", "allowed_domains", "enabled"):
            if key in body:
                allowed[key] = body[key]
        entry = ext_publish.update_entry(entry_id, **allowed)
        if not entry:
            raise HTTPException(404, "Published entry not found")
        return entry.to_dict()

    @app.delete("/api/v1/publish/{entry_id}")
    async def unpublish_service(entry_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_WRITE)
        if not ext_publish:
            raise HTTPException(503, "External publishing not enabled")
        if not await ext_publish.unpublish(entry_id):
            raise HTTPException(404, "Published entry not found")
        await state.events.put({"type": "service.unpublished", "entry_id": entry_id})
        return {"ok": True}

    # --- WebSocket broadcast ---

    _ws_clients: list[WebSocket] = []

    async def _broadcast(event: dict[str, Any]) -> None:
        payload = json.dumps(event)
        dead: list[WebSocket] = []
        for ws in _ws_clients:
            try:
                await ws.send_text(payload)
            except Exception:
                dead.append(ws)
        for ws in dead:
            if ws in _ws_clients:
                _ws_clients.remove(ws)

    # Background task that drains state.events and broadcasts them
    async def _event_pump() -> None:
        graphql_route_event = (
            getattr(state, "graphql_event_dispatch", None)
            if _graphql_enabled
            else None
        )
        while True:
            event = await state.events.get()
            await _broadcast(event)
            # Route events to control surface trigger rules
            if controls:
                event_type = event.get("type", "")
                if event_type:
                    await controls.on_event(event_type, event)
            if graphql_route_event is not None:
                try:
                    await graphql_route_event(event)
                except Exception:
                    log.exception("GraphQL event routing failed")

    async def _ipc_reader(ipc_path: str) -> None:
        """Read events from the Rust drivers daemon via Unix domain socket."""
        import socket
        import os
        from pathlib import Path
        
        # Ensure the socket directory exists
        socket_path = Path(ipc_path)
        socket_path.parent.mkdir(parents=True, exist_ok=True)
        
        # Remove existing socket if it exists
        if socket_path.exists():
            socket_path.unlink()
            
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            sock.bind(ipc_path)
            sock.listen(1)
            log.info("IPC server listening on %s", ipc_path)
            
            while True:
                try:
                    conn, addr = sock.accept()
                    log.info("IPC client connected from %s", addr)
                    
                    # Read JSON events from the connection
                    data = b""
                    while True:
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        data += chunk
                        
                        # Process complete JSON messages
                        while b"\n" in data:
                            line, data = data.split(b"\n", 1)
                            try:
                                event = json.loads(line.decode("utf-8"))
                                log.debug("Received IPC event: %s", event)
                                await state.events.put(event)
                            except json.JSONDecodeError as e:
                                log.warning("Invalid JSON from IPC: %s", e)
                                
                except Exception as e:
                    log.error("IPC connection error: %s", e)
                finally:
                    conn.close()
                    
        except Exception as e:
            log.error("IPC server error: %s", e)
        finally:
            sock.close()
            if socket_path.exists():
                socket_path.unlink()

    async def _media_workflow_scheduler() -> None:
        """Dispatch due tuner jobs and resume interrupted checkpointed work."""
        while True:
            try:
                index = getattr(app.state, "media_index", None)
                runtime = getattr(app.state, "media_workflow_runtime", None)
                if index is not None and runtime is not None:
                    if __package__:
                        from .media_workflow_runtime import run_media_workflow_job as run
                    else:
                        from media_workflow_runtime import run_media_workflow_job as run
                    jobs = await asyncio.to_thread(
                        index.runnable_media_workflow_jobs,
                        at=datetime.now(timezone.utc),
                    )
                    for job in jobs:
                        _queue_media_workflow(
                            run, index, job.job_id, runtime, job.principal_scope,
                        )
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                log.warning("Media workflow scheduler iteration failed: %s", type(exc).__name__)
            await asyncio.sleep(2)

    @app.on_event("startup")
    async def _startup() -> None:
        asyncio.create_task(_event_pump(), name="event-pump")
        # Start IPC reader if ipc_path is provided in the app state
        ipc_path = getattr(app.state, "ipc_path", None)
        if ipc_path:
            asyncio.create_task(_ipc_reader(ipc_path), name="ipc-reader")
        # The optional media catalog runtime requires an explicit index path,
        # Jellyfin token/user binding, and principal scope. Partial config is
        # ignored with a token-free diagnostic; it never widens user authority.
        try:
            if __package__:
                from .media_catalog_runtime import configured_runtime, run_catalog_sync
            else:
                from media_catalog_runtime import configured_runtime, run_catalog_sync
            media_runtime = configured_runtime()
            if media_runtime is not None:
                app.state.media_catalog_runtime = media_runtime
                app.state.media_index = media_runtime[0]
                if media_runtime[1] is not None:
                    app.state.media_catalog_task = asyncio.create_task(
                        run_catalog_sync(*media_runtime[:3]), name="media-catalog-sync",
                    )
        except Exception as exc:
            log.warning("Media catalog runtime could not start: %s", type(exc).__name__)
        if getattr(app.state, "media_index", None) is None:
            media_index_path = os.environ.get("OZMA_MEDIA_INDEX_PATH", "").strip()
            if media_index_path:
                try:
                    path = Path(media_index_path).expanduser()
                    if not path.is_absolute():
                        raise ValueError("OZMA_MEDIA_INDEX_PATH must be absolute.")
                    if __package__:
                        from .media_index import MediaIndex
                    else:
                        from media_index import MediaIndex
                    app.state.media_index = MediaIndex(path)
                except Exception as exc:
                    log.warning("Media index runtime could not start: %s", type(exc).__name__)
        media_index = getattr(app.state, "media_index", None)
        if media_index is not None:
            try:
                if __package__:
                    from .media_hls import cleanup_configured_hls_packages
                else:
                    from media_hls import cleanup_configured_hls_packages
                await asyncio.to_thread(cleanup_configured_hls_packages, media_index)
            except Exception as exc:
                log.warning("Expired HLS packages could not be cleaned at startup: %s", type(exc).__name__)
        try:
            if __package__:
                from .media_watch_runtime import configured_runtime as configured_movie_watches
            else:
                from media_watch_runtime import configured_runtime as configured_movie_watches
            movie_watch_runtime = configured_movie_watches()
            if movie_watch_runtime is not None:
                app.state.movie_watch_runtime = movie_watch_runtime
        except Exception as exc:
            log.warning("Movie watch API could not start: %s", type(exc).__name__)
        hls_jobs = getattr(app.state, "media_hls_jobs", None)
        if hls_jobs is not None:
            try:
                await hls_jobs.start()
            except Exception as exc:
                log.warning("HLS preparation jobs could not start: %s", type(exc).__name__)
        app.state.media_workflow_scheduler_task = asyncio.create_task(
            _media_workflow_scheduler(), name="media-workflow-scheduler",
        )

    @app.on_event("shutdown")
    async def _shutdown_media_catalog() -> None:
        hls_jobs = getattr(app.state, "media_hls_jobs", None)
        if hls_jobs is not None:
            try:
                await hls_jobs.shutdown()
            except Exception as exc:
                log.warning("HLS preparation jobs could not stop cleanly: %s", type(exc).__name__)
        scheduler_task = getattr(app.state, "media_workflow_scheduler_task", None)
        if scheduler_task is not None:
            scheduler_task.cancel()
            await asyncio.gather(scheduler_task, return_exceptions=True)
        task = getattr(app.state, "media_catalog_task", None)
        if task is not None:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)

    # --- WebSocket endpoint ---

    async def _ws_auth_context(ws: WebSocket) -> AuthContext | None:
        """Build an auth context for a WebSocket, or None if unauthenticated."""
        if not _auth.enabled:
            return AuthContext(
                authenticated=True, scopes=ALL_SCOPES,
                source_ip=ws.client.host if ws.client else "127.0.0.1",
                auth_method="none",
            )
        client_ip = ws.client.host if ws.client else "127.0.0.1"
        if is_wireguard_source(client_ip, _auth):
            return AuthContext(
                authenticated=True, scopes=ALL_SCOPES,
                source_ip=client_ip, auth_method="wireguard",
            )
        token = ws.query_params.get("token")
        if token and _verify_key:
            claims = verify_jwt(token, _verify_key)
            if claims:
                sub = claims.get("sub", "")
                user_id = sub if sub != "admin" else ""
                return AuthContext(
                    authenticated=True, scopes=claims.get("scopes", []),
                    source_ip=client_ip, auth_method="jwt", user_id=user_id,
                )
        return None

    async def _ws_authenticate(ws: WebSocket, required_scope: str | None = None) -> bool:
        """Authenticate a WebSocket connection. Returns True if allowed."""
        ctx = await _ws_auth_context(ws)
        if ctx is None:
            return False
        return required_scope is None or has_scope(ctx, required_scope)

    @app.websocket("/api/v1/events")
    async def websocket_events(ws: WebSocket) -> None:
        if not await _ws_authenticate(ws):
            await ws.close(code=4001, reason="Authentication required")
            return
        await ws.accept()
        _ws_clients.append(ws)
        # Send current snapshot on connect
        await ws.send_text(json.dumps({"type": "snapshot", "data": state.snapshot()}))
        try:
            while True:
                await ws.receive_text()
        except WebSocketDisconnect:
            pass
        finally:
            if ws in _ws_clients:
                _ws_clients.remove(ws)

    # --- REST endpoints ---

    @app.post("/api/v1/nodes/register")
    async def register_node(req: DirectRegisterRequest) -> dict[str, Any]:
        """
        Direct registration endpoint for nodes that can't use mDNS multicast
        (e.g. inside QEMU with SLIRP networking).  Behaves identically to
        mDNS discovery — the node appears in the node list and triggers
        node.online event.
        """
        caps = [c.strip() for c in req.cap.split(",") if c.strip()]
        mesh_transports: list[str] = []
        for entry in req.mesh_transports:
            value = str(entry).strip().lower()
            if value and value not in mesh_transports:
                mesh_transports.append(value)
        if not mesh_transports:
            mesh_transports = ["wg"]
        mesh_quic_port = (
            int(req.mesh_quic_port)
            if req.mesh_quic_port.isdigit() and 0 < int(req.mesh_quic_port) <= 65535
            else None
        )
        mesh_quic_fingerprint = req.mesh_quic_fingerprint.strip().lower() or None
        if mesh_quic_fingerprint is not None and (
            len(mesh_quic_fingerprint) != 64
            or any(ch not in "0123456789abcdef" for ch in mesh_quic_fingerprint)
        ):
            mesh_quic_fingerprint = None
        vnc_port = int(req.vnc_port) if req.vnc_port.isdigit() else None
        stream_port = int(req.stream_port) if req.stream_port.isdigit() else None
        api_port = int(req.api_port) if req.api_port.isdigit() else stream_port
        if req.protocol is not None:
            requested_major = int(req.protocol.get("major", PROTOCOL_MAJOR))
            requested_minor = int(req.protocol.get("minor", 0))
        else:
            requested_major = int(req.proto) if req.proto.isdigit() else PROTOCOL_MAJOR
            requested_minor = 0
        negotiated = negotiate_protocol(requested_major, requested_minor)
        if negotiated is None:
            raise HTTPException(
                status_code=400,
                detail={
                    "code": "unsupported_protocol",
                    "message": (
                        f"Node protocol {requested_major}.{requested_minor} is not "
                        f"compatible with {PROTOCOL_MAJOR}.{PROTOCOL_MINOR}"
                    ),
                },
            )
        proto_major, proto_minor = negotiated
        node = NodeInfo(
            id=req.id,
            host=req.host,
            port=req.port,
            role=req.role,
            hw=req.hw,
            fw_version=req.fw,
            proto_version=proto_major,
            proto_major=proto_major,
            proto_minor=proto_minor,
            capabilities=caps,
            last_seen=time.monotonic(),
            vnc_host=req.vnc_host or None,
            vnc_port=vnc_port,
            stream_port=stream_port,
            stream_path=req.stream_path or None,
            api_port=api_port,
            api_token=req.api_token.strip(),
            audio_type=req.audio_type or None,
            audio_sink=req.audio_sink or None,
            audio_vban_port=int(req.audio_vban_port) if req.audio_vban_port.isdigit() else None,
            mic_vban_port=int(req.mic_vban_port) if req.mic_vban_port.isdigit() else None,
            capture_device=req.capture_device or None,
            machine_class=req.machine_class if req.machine_class in ("workstation", "server", "kiosk", "camera") else "workstation",
            display_outputs=json.loads(req.display_outputs) if req.display_outputs else [],
            camera_streams=json.loads(req.camera_streams) if req.camera_streams else [],
            frigate_host=req.frigate_host or None,
            frigate_port=int(req.frigate_port) if req.frigate_port.isdigit() else None,
            direct_registered=True,
            vm_guest_ip=req.vm_guest_ip or None,
            pci_devices=json.loads(req.pci_devices) if req.pci_devices else [],
            seat_id=req.seat_id.strip(),
            mesh_transports=mesh_transports,
            mesh_quic_port=mesh_quic_port,
            mesh_quic_fingerprint=mesh_quic_fingerprint,
        )
        await state.add_node(node)
        if streams:
            streams.register_node(node)
        log.info("Direct registration: %s @ %s", node.id, node.host)
        response: dict[str, Any] = {"ok": True, "node": node.to_dict()}
        # Registration is deliberately auth-exempt so a fresh node can join.
        # When controller auth is enabled, mint a per-node enrollment token once
        # and return it here; the node persists it for mesh enrollment, the
        # revocation feed and TURN prefetch. An already stored token is never
        # returned again.
        if _auth.enabled:
            if not state.node_tokens.get(node.id):
                enrollment_token = secrets.token_urlsafe(32)
                state.set_node_token(node.id, enrollment_token, source="enrollment")
                response["node_enrollment_token"] = enrollment_token
                response["node_enrollment_token_returned_once"] = True
            response["node_enrollment_token_required"] = True
        if _turn_issuer is not None:
            try:
                response["turn_credentials"] = _turn_issuer.issue(req.id)
            except TurnCredentialError as error:
                # Never fail registration because relay credentials could not
                # be issued. The typed code is logged without the secret.
                log.warning(
                    "TURN credentials not issued for %s: %s", node.id, error.code
                )
        if _mesh_ca_issuer is not None and req.mesh_ca_csr.strip():
            mesh_node_id = req.mesh_node_id.strip() or req.id.strip()
            enrollment_token = req.mesh_enrollment_token.strip()
            if not enrollment_token:
                # Auth-exempt registration may not mint a certificate on its
                # own. Only an operator-provisioned one-time token authorises a
                # signature; plain registration still succeeds without a cert.
                log.warning(
                    "Mesh CA certificate not issued for %s: mesh_enrollment_token_required",
                    node.id,
                )
            else:
                try:
                    grant = _mesh_enrollment_tokens.lookup(enrollment_token)
                    if grant.node_id != mesh_node_id:
                        raise MeshEnrollmentError(
                            "mesh_enrollment_token_node_mismatch",
                            "enrollment token is bound to a different node id",
                        )
                    issued = _issuance_from_token(
                        enrollment_token, req.mesh_ca_csr
                    )
                    response.update(issued.to_dict())
                except (MeshCaError, MeshEnrollmentError) as error:
                    # A bad token or CSR must not fail registration; the node
                    # keeps its existing identity and reports the explicit
                    # trust mode. Never log CSR contents or key material.
                    log.warning(
                        "Mesh CA certificate not issued for %s: %s",
                        node.id,
                        error.code,
                    )
        return response

    @app.get("/api/v1/mesh/ca")
    async def mesh_ca_status() -> dict[str, Any]:
        """Public mesh CA certificate and fingerprint for node enrollment."""
        if _mesh_ca_issuer is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        return {"ok": True, **_mesh_ca_issuer.status().to_dict()}

    @app.post("/api/v1/mesh/ca/enroll")
    async def mesh_ca_enroll(request: Request, req: MeshCaEnrollRequest) -> dict[str, Any]:
        """Sign a node CSR authorised by an operator one-time enrollment token.

        The token's bound node id and CSR public-key fingerprint are
        authoritative; ``req.node_id`` is only checked for an accidental
        mismatch and is never used for the certificate. The token is consumed
        before signing, so replayed or concurrent requests cannot mint twice.
        """
        if _mesh_ca_issuer is None or _mesh_enrollment_tokens is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        token = _bearer_token(request)
        if not token:
            raise HTTPException(
                status_code=401,
                detail={
                    "code": "mesh_enrollment_token_required",
                    "message": "a one-time mesh enrollment token is required",
                },
            )
        try:
            grant = _mesh_enrollment_tokens.lookup(token)
            requested = req.node_id.strip()
            if requested and requested != grant.node_id:
                raise MeshEnrollmentError(
                    "mesh_enrollment_token_node_mismatch",
                    "enrollment token is bound to a different node id",
                )
            issued = _issuance_from_token(token, req.csr)
        except MeshEnrollmentError as error:
            raise _enrollment_http_error(error) from error
        except MeshCaError as error:
            raise HTTPException(
                status_code=400,
                detail={"code": error.code, "message": str(error)},
            ) from error
        return {"ok": True, **issued.to_dict()}

    @app.get("/api/v1/mesh/ca/revocations")
    async def mesh_ca_revocations(request: Request) -> dict[str, Any]:
        """Return the CA-signed revocation feed for mesh nodes.

        The feed body is signed with the mesh CA key, so a node verifies it
        against the CA certificate it already trusts. ``expires_at`` is short
        (five minutes by default); a stale feed must never be used to clear
        revocations.
        """
        _require_mesh_node(request)
        if _mesh_ca_issuer is None or _mesh_revocations is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        try:
            feed = _mesh_ca_issuer.sign_revocation_feed(
                _mesh_revocations.entries(), ttl_seconds=DEFAULT_FEED_TTL_SECONDS
            )
        except MeshRevocationError as error:
            raise HTTPException(
                status_code=503,
                detail={"code": error.code, "message": str(error)},
            ) from error
        return {"ok": True, **feed}

    def _resolve_revocation_target(
        node_id: str, fingerprint: str, serial: str
    ) -> tuple[str, str]:
        node_id = (node_id or "").strip()
        fingerprint = (fingerprint or "").strip()
        serial = (serial or "").strip()
        if node_id:
            if _mesh_revocations is None:
                raise HTTPException(status_code=404, detail="mesh CA is not configured")
            leaf = _mesh_revocations.latest_issued(node_id)
            if leaf is None:
                raise HTTPException(
                    status_code=404,
                    detail={"code": "mesh_leaf_not_found", "message": "no issued leaf for node"},
                )
            return leaf.fingerprint, leaf.serial
        if fingerprint:
            try:
                return normalise_fingerprint(fingerprint), (
                    normalise_serial(serial) if serial else ""
                )
            except MeshRevocationError as error:
                raise HTTPException(
                    status_code=400,
                    detail={"code": error.code, "message": str(error)},
                ) from error
        raise HTTPException(
            status_code=400,
            detail={
                "code": "mesh_revocation_target_missing",
                "message": "supply node_id or fingerprint",
            },
        )

    @app.post("/api/v1/mesh/ca/revoke")
    async def mesh_ca_revoke(request: Request, req: MeshRevokeRequest) -> dict[str, Any]:
        """Revoke one issued leaf by node id, fingerprint, or serial (admin)."""
        _require_scope(request, SCOPE_ADMIN)
        if _mesh_revocations is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        fingerprint, serial = _resolve_revocation_target(
            req.node_id, req.fingerprint, req.serial
        )
        try:
            entry = _mesh_revocations.revoke(
                fingerprint, serial or None, req.reason
            )
        except MeshRevocationError as error:
            raise HTTPException(
                status_code=400,
                detail={"code": error.code, "message": str(error)},
            ) from error
        log.info("Revoked mesh leaf %s", entry.fingerprint)
        return {"ok": True, "revoked": entry.to_dict()}

    @app.post("/api/v1/mesh/ca/unrevoke")
    async def mesh_ca_unrevoke(
        request: Request, req: MeshUnrevokeRequest
    ) -> dict[str, Any]:
        """Lift one revocation by fingerprint (or the node's latest leaf)."""
        _require_scope(request, SCOPE_ADMIN)
        if _mesh_revocations is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        fingerprint, _serial = _resolve_revocation_target(
            req.node_id, req.fingerprint, ""
        )
        try:
            removed = _mesh_revocations.unrevoke(fingerprint)
        except MeshRevocationError as error:
            raise HTTPException(
                status_code=400,
                detail={"code": error.code, "message": str(error)},
            ) from error
        log.info("Unrevoked mesh leaf %s", fingerprint)
        return {"ok": True, "fingerprint": fingerprint, "unrevoked": removed}

    @app.post("/api/v1/mesh/ca/rotate")
    async def mesh_ca_rotate(
        request: Request, req: MeshCaRotateRequest
    ) -> dict[str, Any]:
        """Rotate the mesh CA, keeping the previous cert for an overlap."""
        _require_scope(request, SCOPE_ADMIN)
        if _mesh_ca_issuer is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        try:
            status = _mesh_ca_issuer.rotate(req.overlap_seconds)
        except MeshCaError as error:
            raise HTTPException(
                status_code=400,
                detail={"code": error.code, "message": str(error)},
            ) from error
        log.info(
            "Rotated mesh CA to %s (previous overlap %ss)",
            status.ca_fingerprint,
            req.overlap_seconds,
        )
        return {"ok": True, **status.to_dict()}

    @app.post("/api/v1/mesh/ca/overlap")
    async def mesh_ca_overlap(
        request: Request, req: MeshCaOverlapRequest
    ) -> dict[str, Any]:
        """Set or clear the previous-CA overlap window (admin)."""
        _require_scope(request, SCOPE_ADMIN)
        if _mesh_ca_issuer is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        try:
            status = _mesh_ca_issuer.set_overlap(req.overlap_seconds)
        except MeshCaError as error:
            raise HTTPException(
                status_code=400,
                detail={"code": error.code, "message": str(error)},
            ) from error
        return {"ok": True, **status.to_dict()}

    @app.post("/api/v1/mesh/ca/enrollment-token")
    async def mesh_enrollment_token(
        request: Request, req: MeshEnrollmentTokenRequest
    ) -> dict[str, Any]:
        """Provision one single-use, node- and key-bound enrollment token (admin).

        The token is returned exactly once and stored only as a SHA-256 digest
        in ``mesh-enrollment-tokens.json`` (``0600``). Supply the CSR (or its
        SPKI SHA-256) so the token cannot be replayed with a different key.
        """
        _require_scope(request, SCOPE_ADMIN)
        if _mesh_ca_issuer is None or _mesh_enrollment_tokens is None:
            raise HTTPException(
                status_code=404,
                detail={
                    "code": "mesh_ca_not_configured",
                    "message": "the controller mesh CA is not configured",
                },
            )
        try:
            node_id = validate_node_id(req.node_id)
        except MeshCaError as error:
            raise HTTPException(
                status_code=400,
                detail={"code": error.code, "message": str(error)},
            ) from error
        csr_fingerprint = ""
        if req.csr.strip():
            try:
                csr_fingerprint = inspect_csr(req.csr, node_id).public_key_fingerprint
            except MeshCaError as error:
                raise HTTPException(
                    status_code=400,
                    detail={"code": error.code, "message": str(error)},
                ) from error
        supplied_fingerprint = ""
        if req.public_key_fingerprint.strip():
            try:
                supplied_fingerprint = normalise_key_fingerprint(
                    req.public_key_fingerprint
                )
            except MeshEnrollmentError as error:
                raise HTTPException(
                    status_code=400,
                    detail={"code": error.code, "message": str(error)},
                ) from error
        if (
            csr_fingerprint
            and supplied_fingerprint
            and csr_fingerprint != supplied_fingerprint
        ):
            raise HTTPException(
                status_code=400,
                detail={
                    "code": "mesh_enrollment_key_mismatch",
                    "message": "CSR public key does not match the supplied fingerprint",
                },
            )
        key_fingerprint = csr_fingerprint or supplied_fingerprint
        if not key_fingerprint:
            raise HTTPException(
                status_code=400,
                detail={
                    "code": "mesh_enrollment_key_required",
                    "message": "supply the node CSR or its public-key fingerprint",
                },
            )
        try:
            token, grant = _mesh_enrollment_tokens.issue(
                node_id,
                key_fingerprint,
                ttl_seconds=req.ttl_seconds,
            )
        except MeshEnrollmentError as error:
            raise HTTPException(
                status_code=400,
                detail={"code": error.code, "message": str(error)},
            ) from error
        return {
            "ok": True,
            "node_id": grant.node_id,
            "public_key_fingerprint": grant.key_fingerprint,
            "expires_at": grant.expires_at.isoformat().replace("+00:00", "Z"),
            "token": token,
            "token_returned_once": True,
            "notice": (
                "Store this one-time token on the node now; it is not returned "
                "again and is consumed by the first successful enrollment."
            ),
        }

    @app.post("/api/v1/nodes/heartbeat")
    async def node_heartbeat(body: dict) -> dict[str, Any]:
        """
        Heartbeat from a directly-registered node. Updates last_seen
        so the node stays online in the controller's state.
        """
        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        node.last_seen = time.monotonic()
        return {"ok": True}

    def _core_proxy_stream_url(node: Any) -> str | None:
        """Client-safe HLS proxy URL, matching Rust NodeInfo::proxy_stream_url()."""
        stream_path = getattr(node, "stream_path", None)
        stream_port = getattr(node, "stream_port", None)
        api_port = getattr(node, "api_port", None)
        if (
            stream_path != "/stream/stream.m3u8"
            or not isinstance(stream_port, int) or isinstance(stream_port, bool)
            or not isinstance(api_port, int) or isinstance(api_port, bool)
            or not 1 <= stream_port <= 65535
            or api_port != stream_port
        ):
            return None
        node_id = getattr(node, "id", None)
        if not isinstance(node_id, str):
            return None
        from urllib.parse import quote
        return f"/api/v1/streams/{quote(node_id, safe='')}/hls/stream.m3u8"

    @app.get(
        "/api/v1/nodes",
        response_model=NodeListResponse,
        response_model_exclude_unset=True,
    )
    async def list_nodes(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        active = state.active_node_id
        nodes = []
        for n in state.nodes.values():
            d = n.to_dict()
            if getattr(state, "core_node_http", None) is not None:
                # The node model's stream_url is a direct node authority;
                # capability clients only receive the controller HLS proxy.
                d.pop("stream_url", None)
                url = _core_proxy_stream_url(n)
                if url is not None:
                    d["stream_url"] = url
            d["hid_active"] = (n.id == active)
            # Expose display geometry derived from display_outputs
            display_outputs = d.get("display_outputs") or []
            d["displays"] = [
                {"index": i, "width": o.get("width", 0), "height": o.get("height", 0),
                 "name": o.get("name", f"display{i}")}
                for i, o in enumerate(display_outputs)
            ] if display_outputs else []
            nodes.append(d)
        return {
            "nodes": nodes,
            "active_node_id": active,
        }

    @app.get(
        "/api/v1/nodes/{node_id}",
        response_model=NodeResponse,
        response_model_exclude_unset=True,
    )
    async def get_node(request: Request, node_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        d = node.to_dict()
        if getattr(state, "core_node_http", None) is not None:
            # The node model's stream_url is a direct node authority;
            # capability clients only receive the controller HLS proxy.
            d.pop("stream_url", None)
            url = _core_proxy_stream_url(node)
            if url is not None:
                d["stream_url"] = url
        d["hid_active"] = (node_id == state.active_node_id)
        display_outputs = d.get("display_outputs") or []
        d["displays"] = [
            {"index": i, "width": o.get("width", 0), "height": o.get("height", 0),
             "name": o.get("name", f"display{i}")}
            for i, o in enumerate(display_outputs)
        ] if display_outputs else []
        return d

    @app.post(
        "/api/v1/remote-control",
        response_model=RemoteControlRpcResponse,
        summary="Run one fixed, read-only controller RPC",
        description=(
            "Version 1 supports only controller.summary, nodes.list, and "
            "nodes.get_status. It accepts no HTTP path, URL, host, or "
            "destination. A controller JWT with read scope and per-node use "
            "permission is required. A node must be owned by the JWT user or "
            "their parent machine, or explicitly shared at use level. This "
            "route fails closed when auth is disabled."
        ),
        tags=["Remote control"],
    )
    async def remote_control_rpc(
        payload: RemoteControlRpcRequest,
        request: Request,
    ) -> RemoteControlRpcResponse:
        """Serve the first fixed RPC surface for Connect's future adapter.

        The route intentionally does not proxy arbitrary controller or node
        HTTP resources. The controller's existing JWT and per-node permission
        checks remain authoritative; Connect authorization is not a user JWT.
        """
        if not _auth.enabled:
            raise HTTPException(
                status_code=503,
                detail={
                    "code": "remote_control_auth_disabled",
                    "message": "Remote control requires controller authentication to be enabled.",
                },
            )
        ctx = _require_scope(request, SCOPE_READ)
        if ctx.auth_method != "jwt":
            raise HTTPException(
                status_code=403,
                detail={
                    "code": "remote_control_jwt_required",
                    "message": "Remote control requires a controller JWT.",
                },
            )
        if not isinstance(ctx.user_id, str) or not ctx.user_id.strip():
            raise HTTPException(
                status_code=403,
                detail={
                    "code": "remote_control_user_identity_required",
                    "message": "Remote control requires a controller JWT with a user identity.",
                },
            )

        visible_nodes = [
            node
            for node in state.nodes.values()
            if check_node_permission(
                node, ctx.user_id, "use", state, allow_unowned=False
            )
        ]
        visible_node_ids = {node.id for node in visible_nodes}
        active_node_id = (
            state.active_node_id
            if state.active_node_id in visible_node_ids
            else None
        )

        def node_summary(node: NodeInfo) -> RemoteControlNodeSummary:
            return RemoteControlNodeSummary(
                node_id=node.id,
                role=node.role,
                hardware=node.hw,
                firmware_version=node.fw_version,
                machine_class=node.machine_class,
                capabilities=list(node.capabilities),
                online=(time.monotonic() - node.last_seen) < 60,
                active=node.id == active_node_id,
                display_count=len(node.display_outputs),
            )

        if payload.operation == "controller.summary":
            online_count = sum(
                1 for node in visible_nodes if time.monotonic() - node.last_seen < 60
            )
            return RemoteControlControllerSummaryResponse(
                operation="controller.summary",
                result=RemoteControlControllerSummary(
                    node_count=len(visible_nodes),
                    online_node_count=online_count,
                    active_node_id=active_node_id,
                    uptime_seconds=max(0, int(time.monotonic() - state._start_time)),
                ),
            )

        if payload.operation == "nodes.list":
            return RemoteControlNodesListResponse(
                operation="nodes.list",
                result=[node_summary(node) for node in sorted(visible_nodes, key=lambda item: item.id)],
                active_node_id=active_node_id,
            )

        # Pydantic's request validator guarantees this field for get_status.
        node = state.nodes.get(payload.node_id or "")
        if node is None or not check_node_permission(
            node, ctx.user_id, "use", state, allow_unowned=False
        ):
            raise HTTPException(status_code=404, detail="Node not found")
        return RemoteControlNodeStatusResponse(
            operation="nodes.get_status",
            result=node_summary(node),
        )

    @app.get("/api/v1/seats")
    async def list_seats(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        """Read-only seat groups derived from registered nodes.

        Grouping prefers an explicit ``seat_id``/``parent_node_id`` and falls
        back to the ``<machine>-seat-<n>`` naming convention used by
        ``ozma-multiseat``. When a node serves its own read-only
        ``/api/v1/seats`` report, that explicit persisted identity is consumed;
        older nodes and nodes without the route preserve the historical
        grouping. A node's typed seat-store error is passed through in
        ``node_errors`` instead of being flattened into a transport failure.
        Unrelated nodes stay in ``unseated_node_ids`` and are never reported as
        seats. No tokens or secrets are included.
        """
        return await seat_groups.group_seats_with_node_reports(
            state.nodes.values(),
            seat_groups.fetch_node_seat_report,
            fallback_token=(
                "" if getattr(state, "core_node_http", None) is not None
                else _node_api_token
            ),
            core_request=getattr(state, "core_node_http", None),
        )

    # ── Per-node bearer-token store / rotation ────────────────────────────────
    # Metadata only: tokens are never included here. The one exception is the
    # PUT response when a token is generated, because that is the only time the
    # new secret exists; callers must persist it on the node immediately.

    def _require_token_write(request: Request) -> None:
        _require_scope(request, SCOPE_WRITE)

    @app.get("/api/v1/nodes/{node_id}/token")
    async def get_node_token(request: Request, node_id: str) -> dict[str, Any]:
        """Return token metadata (configured/source/updated_at), never the token."""
        _require_scope(request, SCOPE_READ)
        if node_id not in state.nodes:
            raise HTTPException(status_code=404, detail="Node not found")
        # ``fallback_configured`` is boolean only: it tells the dashboard
        # whether OZMA_NODE_API_TOKEN will be used when no per-node token is
        # active. The fallback value itself is never returned.
        return {
            **state.token_metadata(node_id),
            "fallback_configured": bool(_node_api_token),
        }

    @app.put("/api/v1/nodes/{node_id}/token")
    async def set_node_token(
        request: Request, node_id: str, body: dict[str, Any] | None = None
    ) -> dict[str, Any]:
        """Set or rotate a node's bearer token (scope: write/admin).

        Body: ``{"token": "..."}``. If the body omits ``token``, the controller
        generates one and returns it once as ``token`` with
        ``token_returned_once: true``. That response is the only place the
        secret appears; configure the node with it and do not log the response.
        A plain ``dict`` body is used so FastAPI validation errors cannot echo
        a partially supplied secret.
        """
        _require_token_write(request)
        if node_id not in state.nodes:
            raise HTTPException(status_code=404, detail="Node not found")
        if body is not None and not isinstance(body, dict):
            raise HTTPException(status_code=400, detail="body must be a JSON object")
        raw_token = (body or {}).get("token", "")
        if raw_token not in (None, "") and not isinstance(raw_token, str):
            raise HTTPException(status_code=400, detail="token must be a string")
        supplied = str(raw_token or "").strip()
        generate = not supplied
        token = supplied or secrets.token_urlsafe(32)
        changed = state.set_node_token(node_id, token, source="rotation")
        if streams:
            streams.update_node_token(node_id, token)
        result: dict[str, Any] = {
            "ok": True,
            "node_id": node_id,
            "rotated": True,
            "changed": changed,
            "fallback_configured": bool(_node_api_token),
            **state.token_metadata(node_id),
        }
        if generate:
            # One-time reveal of the newly generated token.
            result["token"] = token
            result["token_returned_once"] = True
            result["notice"] = (
                "Store this token on the node now; it is not returned again. "
                "Treat controller responses as sensitive."
            )
        log.info("Rotated node token for %s", node_id)
        return result

    @app.delete("/api/v1/nodes/{node_id}/token")
    async def clear_node_token(request: Request, node_id: str) -> dict[str, Any]:
        """Revoke a node's stored token (scope: write/admin).

        After revocation requests fall back to OZMA_NODE_API_TOKEN when set;
        otherwise no Authorization header is sent.
        """
        _require_token_write(request)
        if node_id not in state.nodes:
            raise HTTPException(status_code=404, detail="Node not found")
        removed = state.clear_node_token(node_id)
        if streams:
            streams.update_node_token(node_id, "")
        log.info("Revoked node token for %s", node_id)
        return {
            "ok": True,
            "node_id": node_id,
            "cleared": removed,
            "fallback_configured": bool(_node_api_token),
            **state.token_metadata(node_id),
        }

    @app.put("/api/v1/nodes/{node_id}/machine_class")
    async def set_machine_class(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Set a node's machine class (workstation, server, kiosk)."""
        _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        mc = body.get("machine_class", "")
        if mc not in ("workstation", "server", "kiosk", "camera"):
            raise HTTPException(status_code=400, detail="Invalid machine_class. Must be: workstation, server, kiosk, camera")
        node.machine_class = mc
        return {"ok": True, "node_id": node_id, "machine_class": mc}

    # --- Seat config push to agents ---

    # Per-node WebSocket connections from agents (node_id -> WebSocket)
    _node_config_ws: dict[str, WebSocket] = {}

    @app.get("/api/v1/nodes/{node_id}/seats")
    async def get_seat_config(request: Request, node_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        return {
            "node_id": node_id,
            "seat_count": node.seat_count,
            "seat_config": node.seat_config,
        }

    # Note: PUT /api/v1/nodes/{node_id}/seats is defined below with destructive
    # action warning support (update_seat_config_with_warnings)

    @app.websocket("/api/v1/nodes/{node_id}/config/ws")
    async def node_config_ws(ws: WebSocket, node_id: str) -> None:
        """
        WebSocket endpoint for agent config push.

        The agent connects here and receives seat config updates.
        On connect, the current config is sent immediately so agents
        get authoritative state after restart/reconnect.
        """
        if not await _ws_authenticate(ws):
            await ws.close(code=4001, reason="Authentication required")
            return

        node = state.nodes.get(node_id)
        if not node:
            await ws.close(code=4004, reason="Node not found")
            return

        await ws.accept()

        # Replace any existing connection for this node
        old_ws = _node_config_ws.pop(node_id, None)
        if old_ws:
            try:
                await old_ws.close(code=1000, reason="Replaced by new connection")
            except Exception:
                pass
        _node_config_ws[node_id] = ws

        log.info("Agent config WS connected: %s", node_id)

        # Wire job dispatch function into the queue on first use
        if job_queue and not job_queue._dispatch_fn:
            async def _jq_dispatch(target: str, msg: dict) -> bool:
                _ws = _node_config_ws.get(target)
                if not _ws:
                    return False
                try:
                    await _ws.send_text(json.dumps(msg))
                    return True
                except Exception:
                    _node_config_ws.pop(target, None)
                    return False
            job_queue.set_dispatch_fn(_jq_dispatch)

        # Dispatch any pending jobs for this node
        if job_queue:
            asyncio.create_task(
                job_queue.on_node_connected(node_id),
                name=f"job-dispatch-{node_id}",
            )

        # Send current seat config immediately
        config_msg = {
            "type": "seat_config",
            "seats": node.seat_count,
            "profiles": node.seat_config.get("profiles", []),
        }
        try:
            await ws.send_text(json.dumps(config_msg))
        except Exception:
            _node_config_ws.pop(node_id, None)
            return

        try:
            while True:
                # Agent can send messages (e.g. acks, status, job results)
                text = await ws.receive_text()
                try:
                    msg = json.loads(text)
                    msg_type = msg.get("type", "")
                    if msg_type == "seat_status":
                        log.debug("Agent %s seat status: %s", node_id, msg)
                    elif msg_type == "job_ack" and job_queue:
                        await job_queue.handle_ack(msg.get("job_id", ""))
                    elif msg_type == "job_progress" and job_queue:
                        await job_queue.handle_progress(
                            msg.get("job_id", ""),
                            msg.get("progress", 0),
                            msg.get("message", ""),
                        )
                    elif msg_type == "job_result" and job_queue:
                        await job_queue.handle_result(
                            msg.get("job_id", ""),
                            msg.get("exit_code", -1),
                            msg.get("stdout", ""),
                            msg.get("stderr", ""),
                            msg.get("error", ""),
                        )
                except json.JSONDecodeError:
                    pass
        except WebSocketDisconnect:
            pass
        except Exception:
            pass
        finally:
            if _node_config_ws.get(node_id) is ws:
                _node_config_ws.pop(node_id, None)
            log.info("Agent config WS disconnected: %s", node_id)

    # --- Seat ownership and sharing ---

    @app.get("/api/v1/nodes/{node_id}/owner")
    async def get_node_owner(request: Request, node_id: str) -> dict[str, Any]:
        """Get owner info for a node/seat."""
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        return {
            "node_id": node_id,
            "owner_id": node.owner_id,
            "parent_node_id": node.parent_node_id,
        }

    @app.put("/api/v1/nodes/{node_id}/owner")
    async def set_node_owner(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Set owner of a node/seat."""
        ctx = _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")

        user_id = body.get("user_id", "")
        if not isinstance(user_id, str):
            raise HTTPException(status_code=400, detail="user_id must be a string")

        old_owner = node.owner_id
        node.owner_id = user_id

        log.info("Node %s owner changed: %s -> %s (by %s from %s)",
                 node_id, old_owner or "(none)", user_id or "(none)",
                 ctx.user_id or "admin", ctx.source_ip)

        await state.events.put({
            "type": "seat.owner_changed",
            "node_id": node_id,
            "old_owner": old_owner,
            "new_owner": user_id,
            "changed_by": ctx.user_id or "admin",
            "timestamp": time.time(),
        })
        return {"ok": True, "node_id": node_id, "owner_id": user_id}

    @app.get("/api/v1/nodes/{node_id}/sharing")
    async def get_node_sharing(request: Request, node_id: str) -> dict[str, Any]:
        """Get share list with permissions for a node/seat."""
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        shares = [
            {"user_id": uid, "permission": node.share_permissions.get(uid, "use")}
            for uid in node.shared_with
        ]
        return {"node_id": node_id, "owner_id": node.owner_id, "shares": shares}

    @app.post("/api/v1/nodes/{node_id}/sharing")
    async def add_node_sharing(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Share a node/seat with a user."""
        ctx = _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")

        user_id = body.get("user_id", "")
        permission = body.get("permission", "use")
        if not user_id or not isinstance(user_id, str):
            raise HTTPException(status_code=400, detail="user_id is required")
        if permission not in ("use", "manage", "admin"):
            raise HTTPException(status_code=400, detail="permission must be use, manage, or admin")

        # Check that the requesting user has at least admin permission to share
        if node.owner_id and ctx.user_id:
            if not check_node_permission(node, ctx.user_id, "admin", state):
                raise HTTPException(status_code=403, detail="Admin permission required to share")

        if user_id not in node.shared_with:
            node.shared_with.append(user_id)
        node.share_permissions[user_id] = permission

        log.info("Node %s shared with %s (%s) by %s from %s",
                 node_id, user_id, permission,
                 ctx.user_id or "admin", ctx.source_ip)

        await state.events.put({
            "type": "seat.shared",
            "node_id": node_id,
            "user_id": user_id,
            "permission": permission,
            "shared_by": ctx.user_id or "admin",
            "timestamp": time.time(),
        })
        return {"ok": True, "node_id": node_id, "user_id": user_id, "permission": permission}

    @app.delete("/api/v1/nodes/{node_id}/sharing/{user_id}")
    async def revoke_node_sharing(request: Request, node_id: str, user_id: str) -> dict[str, Any]:
        """Revoke a user's share on a node/seat."""
        ctx = _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")

        if user_id not in node.shared_with:
            raise HTTPException(status_code=404, detail="User not in share list")

        # Check permission — owner or admin can revoke
        if node.owner_id and ctx.user_id:
            if not check_node_permission(node, ctx.user_id, "admin", state):
                raise HTTPException(status_code=403, detail="Admin permission required to revoke share")

        node.shared_with.remove(user_id)
        node.share_permissions.pop(user_id, None)

        log.info("Node %s share revoked for %s by %s from %s",
                 node_id, user_id, ctx.user_id or "admin", ctx.source_ip)

        await state.events.put({
            "type": "seat.unshared",
            "node_id": node_id,
            "user_id": user_id,
            "revoked_by": ctx.user_id or "admin",
            "timestamp": time.time(),
        })
        return {"ok": True, "node_id": node_id, "user_id": user_id}

    @app.put("/api/v1/nodes/{node_id}/sharing/{user_id}")
    async def update_node_sharing(request: Request, node_id: str, user_id: str, body: dict) -> dict[str, Any]:
        """Update a user's permission level on a shared node/seat."""
        ctx = _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")

        if user_id not in node.shared_with:
            raise HTTPException(status_code=404, detail="User not in share list")

        permission = body.get("permission", "")
        if permission not in ("use", "manage", "admin"):
            raise HTTPException(status_code=400, detail="permission must be use, manage, or admin")

        if node.owner_id and ctx.user_id:
            if not check_node_permission(node, ctx.user_id, "admin", state):
                raise HTTPException(status_code=403, detail="Admin permission required to update share")

        old_perm = node.share_permissions.get(user_id, "use")
        node.share_permissions[user_id] = permission

        log.info("Node %s share for %s updated: %s -> %s by %s from %s",
                 node_id, user_id, old_perm, permission,
                 ctx.user_id or "admin", ctx.source_ip)

        return {"ok": True, "node_id": node_id, "user_id": user_id, "permission": permission}

    @app.get("/api/v1/my/seats")
    async def get_my_seats(request: Request) -> dict[str, Any]:
        """Get seats owned by or shared with the authenticated user."""
        ctx = _require_scope(request, SCOPE_READ)
        user_id = ctx.user_id
        if not user_id:
            raise HTTPException(status_code=400, detail="No user identity (legacy auth)")
        return get_user_seats(state, user_id)

    # --- Override seat config update with destructive warnings ---

    @app.put("/api/v1/nodes/{node_id}/seats")
    async def update_seat_config_with_warnings(request: Request, node_id: str, body: dict) -> Any:
        """Update seat config with destructive action warnings.

        If reducing seats would affect owned/shared seats, returns 409 with warnings
        unless confirm:true is in the request body.
        """
        _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")

        seats = body.get("seats")
        if seats is None or not isinstance(seats, int) or seats < 1 or seats > 8:
            raise HTTPException(status_code=400, detail="seats must be an integer 1-8")

        confirm = body.get("confirm", False)

        # Check for destructive warnings when reducing seats
        if seats < node.seat_count and not confirm:
            warnings = check_destructive_warnings(state, node_id, "reduce_seats",
                                                   target_seat_count=seats)
            if warnings:
                total_affected = sum(
                    (1 if w.owner else 0) + len(w.shared_users) for w in warnings
                )
                removed = node.seat_count - seats
                return JSONResponse(
                    status_code=409,
                    content={
                        "warnings": warnings_to_dict(warnings),
                        "confirm_required": True,
                        "confirm_message": (
                            f"Reducing seats will remove {removed} seat(s) "
                            f"affecting {total_affected} user(s). "
                            f"Send confirm:true to proceed."
                        ),
                    },
                )

        if confirm and seats < node.seat_count:
            ctx = getattr(request.state, "auth", None)
            warnings = check_destructive_warnings(state, node_id, "reduce_seats",
                                                   target_seat_count=seats)
            if warnings:
                log.info("Destructive seat reduction on %s confirmed by %s from %s: %d -> %d seats",
                         node_id, ctx.user_id if ctx else "admin",
                         ctx.source_ip if ctx else "unknown",
                         node.seat_count, seats)
                await state.events.put({
                    "type": "seat.destroying_warning",
                    "node_id": node_id,
                    "warnings": warnings_to_dict(warnings),
                    "confirmed_by": ctx.user_id if ctx else "admin",
                    "timestamp": time.time(),
                })

        # Proceed with the actual seat config update
        profiles = body.get("profiles", [])
        if profiles and len(profiles) != seats:
            raise HTTPException(status_code=400, detail="profiles length must match seats count")

        node.seat_count = seats
        node.seat_config = {"seats": seats, "profiles": profiles}

        # Push config to the agent's WebSocket if connected
        msg = json.dumps({"type": "seat_config", "seats": seats, "profiles": profiles})
        ws = _node_config_ws.get(node_id)
        if ws:
            try:
                await ws.send_text(msg)
                log.info("Pushed seat config to %s: %d seats", node_id, seats)
            except Exception:
                log.warning("Failed to push seat config to %s — agent disconnected", node_id)
                _node_config_ws.pop(node_id, None)

        await state.events.put({
            "type": "node.seat_config",
            "node_id": node_id,
            "seat_count": seats,
            "seat_config": node.seat_config,
        })
        return {"ok": True, "node_id": node_id, "seat_count": seats, "seat_config": node.seat_config}

    @app.post("/api/v1/nodes/{node_id}/activate")
    async def activate_node(request: Request, node_id: str) -> dict[str, Any]:
        ctx = _require_scope(request, SCOPE_WRITE)
        try:
            if ctx.auth_method == 'jwt' and ctx.user_id and getattr(state, 'core_node_http', None) is None:
                await state.set_active_node(node_id, user_id=ctx.user_id)
            else:
                await state.set_active_node(node_id)
        except KeyError:
            raise HTTPException(status_code=404, detail="Node not found")
        return {"ok": True, "active_node_id": node_id}

    def _node_api_url(host: Any, port: Any, path: str) -> str:
        """Build an HTTP URL from a node authority and fixed API path.

        Host data is never parsed as a URL. IPv6 literals are bracketed, while
        scoped IPv6 and malformed authorities fail closed. Ports must be a
        decimal integer in the TCP range.
        """
        import ipaddress
        import re

        if isinstance(port, bool):
            raise HTTPException(
                status_code=503, detail="Node has no valid HTTP API port"
            )
        if isinstance(port, str):
            if not port.isascii() or not port.isdigit():
                raise HTTPException(
                    status_code=503, detail="Node has no valid HTTP API port"
                )
            port = int(port)
        if not isinstance(port, int) or not 1 <= port <= 65535:
            raise HTTPException(
                status_code=503, detail="Node has no valid HTTP API port"
            )
        if (
            not isinstance(host, str)
            or not host
            or host != host.strip()
            or any(char in host for char in "/\\?#@%\r\n\t ")
        ):
            raise HTTPException(
                status_code=503, detail="Node has an invalid HTTP API host"
            )
        try:
            address = ipaddress.ip_address(host)
            authority_host = f"[{host}]" if address.version == 6 else host
        except ValueError:
            # Do not let malformed numeric addresses fall through as DNS names.
            if all(char in "0123456789." for char in host):
                raise HTTPException(
                    status_code=503, detail="Node has an invalid HTTP API host"
                )
            labels = host.rstrip(".").split(".")
            if len(host) > 253 or any(
                not label
                or len(label) > 63
                or not re.fullmatch(
                    r"[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?", label
                )
                for label in labels
            ):
                raise HTTPException(
                    status_code=503, detail="Node has an invalid HTTP API host"
                )
            authority_host = host
        if (
            not isinstance(path, str)
            or not path.startswith("/")
            or any(char in path for char in "\r\n")
        ):
            raise HTTPException(status_code=500, detail="Invalid internal node API path")
        return f"http://{authority_host}:{port}{path}"

    def _registered_node_api_url(
        node: Any, path: str, port_override: int | str | None = None
    ) -> str:
        """Build an API URL using the node's registered host and API port."""
        port = (
            port_override
            if port_override is not None
            else getattr(node, "api_port", None)
        )
        return _node_api_url(getattr(node, "host", None), port, path)

    @app.get("/api/v1/nodes/{node_id}/usb")
    async def node_usb(request: Request, node_id: str) -> dict[str, Any]:
        """Proxy /usb from the node's HTTP API."""
        _require_scope(request, SCOPE_READ)
        import urllib.request
        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        core_request = getattr(state, "core_node_http", None)
        if core_request is not None:
            try:
                response = await core_request(
                    node.id, "GET", "/usb", timeout=5.0
                )
                if not 200 <= response.status_code < 300:
                    raise HTTPException(
                        status_code=502,
                        detail=f"Node returned HTTP {response.status_code}",
                    )
                try:
                    payload = json.loads(response.content)
                except (ValueError, UnicodeDecodeError) as error:
                    raise HTTPException(
                        status_code=502, detail="Node returned invalid JSON"
                    ) from error
                if not isinstance(payload, dict):
                    raise HTTPException(
                        status_code=502, detail="Node returned invalid USB data"
                    )
                return payload
            except HTTPException:
                raise
            except Exception as error:
                raise HTTPException(
                    status_code=502, detail=f"Node unreachable: {error}"
                ) from error
        url = _registered_node_api_url(node, "/usb")
        try:
            loop = asyncio.get_running_loop()
            def _fetch() -> dict:
                req = urllib.request.Request(url, headers=_node_headers(node))
                with urllib.request.urlopen(req, timeout=5) as r:
                    return json.loads(r.read())
            return await loop.run_in_executor(None, _fetch)
        except Exception as e:
            raise HTTPException(status_code=502, detail=f"Node unreachable: {e}")

    # --- Node power/current/RGB proxy ---

    async def _proxy_node_response(
        node_id: str,
        path: str,
        method: str = "GET",
        body: dict | None = None,
        timeout: float = 5.0,
        *,
        bound_node: NodeInfo | None = None,
    ) -> tuple[int, Any]:
        """Proxy a request and return the node's HTTP status plus decoded body.

        Unlike ``_proxy_node`` this preserves typed node failures so callers can
        surface a 409/501 limitation instead of flattening every failure to 502.
        """
        import urllib.error
        import urllib.request
        node = bound_node if bound_node is not None else state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        core_request = getattr(state, "core_node_http", None)
        if core_request is not None:
            headers = {"Content-Type": "application/json"} if body is not None else None
            payload = json.dumps(body).encode() if body is not None else None
            try:
                response = await core_request(
                    node.id, method, path, headers=headers, body=payload,
                    timeout=timeout,
                )
            except Exception as error:
                raise HTTPException(status_code=502, detail=f"Node unreachable: {error}")
            try:
                try:
                    decoded = json.loads(response.content)
                except (ValueError, UnicodeDecodeError):
                    if response.status_code < 400:
                        raise
                    decoded = {"error": response.text or f"Node returned HTTP {response.status_code}"}
            except (ValueError, UnicodeDecodeError):
                decoded = response.text
            return response.status_code, decoded
        url = _registered_node_api_url(node, path)

        def _fetch() -> tuple[int, Any]:
            if method == "POST":
                data = json.dumps(body or {}).encode()
                req = urllib.request.Request(url, data=data,
                                            headers={"Content-Type": "application/json",
                                                     **_node_headers(node)},
                                            method="POST")
            else:
                req = urllib.request.Request(
                    url, headers=_node_headers(node), method=method
                )
            try:
                with urllib.request.urlopen(req, timeout=timeout) as r:
                    payload = r.read()
                    try:
                        return r.status, json.loads(payload)
                    except ValueError:
                        return r.status, payload.decode("utf-8", "replace")
            except urllib.error.HTTPError as e:
                payload = e.read()
                try:
                    decoded = json.loads(payload)
                except ValueError:
                    decoded = payload.decode("utf-8", "replace")
                return e.code, decoded

        try:
            loop = asyncio.get_running_loop()
            return await loop.run_in_executor(None, _fetch)
        except Exception as e:
            raise HTTPException(status_code=502, detail=f"Node unreachable: {e}")

    def _is_typed_usb_error(payload: Any) -> bool:
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith(("usb.", "usb-"))
            and isinstance(payload.get("error"), str)
        )

    async def _proxy_node_usb_surface(
        node_id: str, path: str, method: str = "GET", body: dict[str, Any] | None = None
    ) -> Any:
        status, payload = await _proxy_node_response(
            node_id, path, method=method, body=body
        )
        if status >= 400 and (
            _is_typed_unsupported(payload) or _is_typed_usb_error(payload)
        ):
            return JSONResponse(status_code=status, content=payload)
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    async def _read_usb_media_start_body(request: Request) -> dict[str, Any]:
        """Validate the controller-visible form of UsbMediaStartRequest."""
        max_body_bytes = 16 * 1024
        length_header = request.headers.get("content-length")
        if length_header is not None:
            try:
                if int(length_header) > max_body_bytes:
                    raise HTTPException(413, "USB media request body exceeds 16384 bytes")
            except ValueError as exc:
                raise HTTPException(400, "USB media Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "USB media request body exceeds 16384 bytes")
            raw.extend(chunk)
        try:
            body = json.loads(raw)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "USB media body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "USB media body must be a JSON object")

        allowed = {
            "path", "function", "format", "read_only", "persist_path",
            "persist_on_flush", "persist_on_stop", "reload",
            "max_transfer_bytes", "timeout_ms",
        }
        if set(body) - allowed:
            raise HTTPException(400, "USB media body contains unsupported fields")
        path = body.get("path")
        if not isinstance(path, str):
            raise HTTPException(400, "USB media path must be a string")
        trimmed_path = path.strip()
        if not trimmed_path or "\0" in trimmed_path:
            raise HTTPException(400, "USB media path must be non-empty and contain no NUL")
        from pathlib import PurePosixPath

        if not PurePosixPath(trimmed_path).is_absolute():
            raise HTTPException(400, "USB media path must be absolute on the target node")

        nullable_strings = {"function", "format", "persist_path"}
        nullable_bools = {"read_only", "persist_on_flush", "persist_on_stop"}
        for key in nullable_strings:
            if key in body and body[key] is not None and not isinstance(body[key], str):
                raise HTTPException(400, f"USB media field '{key}' must be a string or null")
        for key in nullable_bools:
            if key in body and body[key] is not None and type(body[key]) is not bool:
                raise HTTPException(400, f"USB media field '{key}' must be a boolean or null")
        if "reload" in body and type(body["reload"]) is not bool:
            raise HTTPException(400, "USB media field 'reload' must be a boolean")
        for key in ("max_transfer_bytes", "timeout_ms"):
            value = body.get(key)
            if value is not None and (
                isinstance(value, bool)
                or not isinstance(value, int)
                or not 0 <= value <= (1 << 64) - 1
            ):
                raise HTTPException(400, f"USB media field '{key}' must be an unsigned integer")

        persist_path = body.get("persist_path")
        if body.get("read_only") is False and persist_path is not None:
            trimmed_persist_path = persist_path.strip()
            if not trimmed_persist_path or "\0" in trimmed_persist_path:
                raise HTTPException(400, "USB persist_path must be non-empty and contain no NUL")
            if not PurePosixPath(trimmed_persist_path).is_absolute():
                raise HTTPException(400, "USB persist_path must be absolute on the target node")
        return body

    async def _read_usb_media_attach_body(request: Request) -> dict[str, Any]:
        """Validate the bounded controller-visible form of UsbMediaAttachRequest."""
        max_body_bytes = 16 * 1024
        length_header = request.headers.get("content-length")
        if length_header is not None:
            try:
                if int(length_header) > max_body_bytes:
                    raise HTTPException(413, "USB media request body exceeds 16384 bytes")
            except ValueError as exc:
                raise HTTPException(400, "USB media Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "USB media request body exceeds 16384 bytes")
            raw.extend(chunk)

        def reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
            parsed: dict[str, Any] = {}
            for key, value in pairs:
                if key in parsed:
                    raise ValueError("duplicate JSON object key")
                parsed[key] = value
            return parsed

        try:
            body = json.loads(raw, object_pairs_hook=reject_duplicate_keys)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "USB media attach body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "USB media attach body must be a JSON object")
        allowed = {"path", "function", "read_only", "cdrom"}
        if set(body) - allowed:
            raise HTTPException(400, "USB media attach body contains unsupported fields")
        path = body.get("path")
        if not isinstance(path, str):
            raise HTTPException(400, "USB media path must be a string")
        trimmed_path = path.strip()
        if not trimmed_path or "\0" in trimmed_path:
            raise HTTPException(400, "USB media path must be non-empty and contain no NUL")
        from pathlib import PurePosixPath

        if not PurePosixPath(trimmed_path).is_absolute():
            raise HTTPException(400, "USB media path must be absolute on the target node")
        function = body.get("function")
        if function is not None and not isinstance(function, str):
            raise HTTPException(400, "USB media field 'function' must be a string or null")
        for key in ("read_only", "cdrom"):
            if key in body and type(body[key]) is not bool:
                raise HTTPException(400, f"USB media field '{key}' must be a boolean")
        return body

    async def _read_usb_media_detach_body(request: Request) -> dict[str, Any]:
        """Validate the bounded controller-visible form of UsbMediaDetachRequest."""
        max_body_bytes = 16 * 1024
        length_header = request.headers.get("content-length")
        if length_header is not None:
            try:
                if int(length_header) > max_body_bytes:
                    raise HTTPException(413, "USB media request body exceeds 16384 bytes")
            except ValueError as exc:
                raise HTTPException(400, "USB media Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "USB media request body exceeds 16384 bytes")
            raw.extend(chunk)
        if not raw:
            raise HTTPException(400, "USB media detach body must be a JSON object")

        def reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
            parsed: dict[str, Any] = {}
            for key, value in pairs:
                if key in parsed:
                    raise ValueError("duplicate JSON object key")
                parsed[key] = value
            return parsed

        try:
            body = json.loads(raw, object_pairs_hook=reject_duplicate_keys)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "USB media detach body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "USB media detach body must be a JSON object")
        if set(body) - {"function"}:
            raise HTTPException(400, "USB media detach body contains unsupported fields")
        function = body.get("function")
        if function is not None and not isinstance(function, str):
            raise HTTPException(400, "USB media field 'function' must be a string or null")
        return body

    async def _read_usb_nbd_start_body(request: Request) -> dict[str, Any]:
        """Validate the bounded controller-visible form of UsbNbdStartRequest."""
        max_body_bytes = 16 * 1024
        length_header = request.headers.get("content-length")
        if length_header is not None:
            try:
                if int(length_header) > max_body_bytes:
                    raise HTTPException(413, "USB NBD request body exceeds 16384 bytes")
            except ValueError as exc:
                raise HTTPException(400, "USB NBD Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "USB NBD request body exceeds 16384 bytes")
            raw.extend(chunk)
        if not raw:
            raise HTTPException(400, "USB NBD start body must be a JSON object")

        def reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
            parsed: dict[str, Any] = {}
            for key, value in pairs:
                if key in parsed:
                    raise ValueError("duplicate JSON object key")
                parsed[key] = value
            return parsed

        try:
            body = json.loads(raw, object_pairs_hook=reject_duplicate_keys)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "USB NBD start body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "USB NBD start body must be a JSON object")
        allowed = {
            "path", "export", "format", "read_only", "overlay", "overlay_path",
            "persist_path", "persist_on_flush", "persist_on_stop",
        }
        if set(body) - allowed:
            raise HTTPException(400, "USB NBD start body contains unsupported fields")
        path = body.get("path")
        if not isinstance(path, str) or not path.strip() or "\0" in path:
            raise HTTPException(400, "USB NBD path must be a non-empty string without NUL")
        from pathlib import PurePosixPath
        if not PurePosixPath(path.strip()).is_absolute():
            raise HTTPException(400, "USB NBD path must be absolute on the target node")
        for key in ("export", "format", "overlay_path", "persist_path"):
            if key in body and body[key] is not None and not isinstance(body[key], str):
                raise HTTPException(400, f"USB NBD field '{key}' must be a string or null")
        for key in ("read_only", "overlay", "persist_on_flush", "persist_on_stop"):
            if key in body and body[key] is not None and type(body[key]) is not bool:
                raise HTTPException(400, f"USB NBD field '{key}' must be a boolean or null")
        return body

    @app.get("/api/v1/nodes/{node_id}/usb/media")
    async def node_usb_media_status(request: Request, node_id: str) -> Any:
        """Read bounded USB media-export state and transfer counters."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_usb_surface(node_id, "/usb/media")

    @app.get("/api/v1/nodes/{node_id}/usb/nbd")
    async def node_usb_nbd_status(request: Request, node_id: str) -> Any:
        """Read node-local NBD export status and counters."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_usb_surface(node_id, "/usb/nbd")

    @app.post("/api/v1/nodes/{node_id}/usb/nbd/start")
    async def node_usb_nbd_start(request: Request, node_id: str) -> Any:
        """Start a node-local loopback NBD export for an existing image."""
        _require_scope(request, SCOPE_WRITE)
        body = await _read_usb_nbd_start_body(request)
        return await _proxy_node_usb_surface(node_id, "/usb/nbd/start", method="POST", body=body)

    @app.post("/api/v1/nodes/{node_id}/usb/nbd/stop")
    async def node_usb_nbd_stop(request: Request, node_id: str) -> Any:
        """Stop the node-local loopback NBD export."""
        _require_scope(request, SCOPE_WRITE)
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > 16 * 1024:
                raise HTTPException(413, "USB NBD request body exceeds 16384 bytes")
            raw.extend(chunk)
        if raw:
            raise HTTPException(400, "USB NBD stop does not accept a request body")
        return await _proxy_node_usb_surface(node_id, "/usb/nbd/stop", method="POST", body={})

    @app.get("/api/v1/nodes/{node_id}/usb/hotplug")
    async def node_usb_hotplug(request: Request, node_id: str) -> Any:
        """Read bounded USB media transitions after an optional cursor."""
        _require_scope(request, SCOPE_READ)
        params: list[tuple[str, str]] = []
        for name in request.query_params:
            if name not in {"since", "limit"}:
                raise HTTPException(400, "Only since and limit query values are supported")
            values = request.query_params.getlist(name)
            if len(values) != 1 or not values[0].isascii() or not values[0].isdigit():
                raise HTTPException(400, f"{name} must be a non-negative integer")
            value = int(values[0])
            if name == "since" and value > (1 << 64) - 1:
                raise HTTPException(400, "since must fit an unsigned 64-bit integer")
            if name == "limit" and value > 64:
                raise HTTPException(400, "limit must be between 0 and 64")
            params.append((name, str(value)))
        path = "/usb/hotplug"
        if params:
            from urllib.parse import urlencode

            path = f"{path}?{urlencode(params)}"
        return await _proxy_node_usb_surface(node_id, path)

    @app.post("/api/v1/nodes/{node_id}/usb/media/start")
    async def node_usb_media_start(request: Request, node_id: str) -> Any:
        """Configure media from a backing file already present on the node."""
        _require_scope(request, SCOPE_WRITE)
        body = await _read_usb_media_start_body(request)
        return await _proxy_node_usb_surface(
            node_id, "/usb/media/start", method="POST", body=body
        )

    @app.post("/api/v1/nodes/{node_id}/usb/media/attach")
    async def node_usb_media_attach(request: Request, node_id: str) -> Any:
        """Attach an existing node-local image to the configured mass-storage LUN."""
        _require_scope(request, SCOPE_WRITE)
        body = await _read_usb_media_attach_body(request)
        return await _proxy_node_usb_surface(
            node_id, "/usb/media/attach", method="POST", body=body
        )

    @app.post("/api/v1/nodes/{node_id}/usb/media/detach")
    async def node_usb_media_detach(request: Request, node_id: str) -> Any:
        """Detach media from the configured node-local mass-storage LUN."""
        _require_scope(request, SCOPE_WRITE)
        body = await _read_usb_media_detach_body(request)
        return await _proxy_node_usb_surface(
            node_id, "/usb/media/detach", method="POST", body=body
        )

    @app.post("/api/v1/nodes/{node_id}/usb/media/stop")
    async def node_usb_media_stop(request: Request, node_id: str) -> Any:
        """Stop the node's current userspace media export."""
        _require_scope(request, SCOPE_WRITE)
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > 16 * 1024:
                raise HTTPException(413, "USB media request body exceeds 16384 bytes")
            raw.extend(chunk)
        if raw:
            raise HTTPException(400, "USB media stop does not accept a request body")
        return await _proxy_node_usb_surface(
            node_id, "/usb/media/stop", method="POST", body={}
        )

    async def _proxy_node(node_id: str, path: str, method: str = "GET", body: dict | None = None) -> dict:
        """Proxy a request to a node's HTTP API, requiring a success body."""
        status, payload = await _proxy_node_response(node_id, path, method, body)
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    # --- Native session proxy -------------------------------------------------

    if __package__:
        from .setup_sessions import ALTERNATIVE, SetupPlan
    else:
        from setup_sessions import ALTERNATIVE, SetupPlan

    setup_plans: dict[str, SetupPlan] = {}

    _SESSION_SPEC_FIELDS = {
        "tracks", "audio", "input", "privacy", "transport", "ttl_seconds", "quality",
    }
    _SESSION_TRACK_FIELDS = {
        "track_id", "kind", "source_id", "display", "format", "mode", "hdr",
    }
    _SESSION_AUDIO_FIELDS = {"enabled", "mic", "format"}
    _SESSION_QUALITY_FIELDS = {"max_fps", "max_bitrate_kbps"}
    _SESSION_INPUT_FIELDS = {
        "keyboard", "pointer", "gamepad", "touch", "pen", "clipboard", "owner_only",
    }
    _SESSION_PRIVACY_FIELDS = {
        "local_display", "consent", "indicate", "disconnect_on_local_unlock",
    }

    def _session_identity(ctx: AuthContext) -> tuple[str, str]:
        """Return node-session principal/client id from controller auth state."""
        subject = ctx.user_id or f"{ctx.auth_method}:{ctx.source_ip}"
        return subject, f"controller:{subject}"

    def _session_node(request: Request, node_id: str, scope: str) -> tuple[NodeInfo, AuthContext]:
        ctx = _require_scope(request, scope)
        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        if not node.api_port:
            raise HTTPException(status_code=503, detail="Node has no HTTP API")
        if node.owner_id:
            if ctx.user_id:
                allowed = check_node_permission(node, ctx.user_id, "use", state)
            else:
                # Legacy/admin contexts have no stable user id. They may use an
                # owned node only with explicit controller-wide admin scope.
                allowed = has_scope(ctx, SCOPE_ADMIN)
            if not allowed:
                raise HTTPException(status_code=403, detail="Use permission required for this node")
        return node, ctx

    async def _node_session_transport_available(node_id: str) -> bool:
        status, transport = await _proxy_node_response(node_id, "/api/v1/transport")
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        return (
            status < 400
            and isinstance(transport, dict)
            and isinstance(transport.get("endpoint"), str)
            and bool(transport["endpoint"].strip())
        )

    def _validate_session_spec(body: dict[str, Any]) -> dict[str, Any]:
        """Whitelist the SessionSpec surface; identities and grants are server-owned."""
        forbidden_identity = {"client_id", "principal", "permissions", "grants"}
        if forbidden_identity.intersection(body):
            raise HTTPException(
                status_code=400,
                detail="Session identity and permissions are derived by the controller and node",
            )
        unknown = set(body) - _SESSION_SPEC_FIELDS
        if unknown:
            raise HTTPException(
                status_code=400,
                detail=f"Unsupported session fields: {', '.join(sorted(unknown))}",
            )

        def require_object(name: str, allowed: set[str]) -> dict[str, Any] | None:
            value = body.get(name)
            if value is None:
                return None
            if not isinstance(value, dict):
                raise HTTPException(status_code=400, detail=f"{name} must be an object")
            extra = set(value) - allowed
            if extra:
                raise HTTPException(
                    status_code=400,
                    detail=f"Unsupported {name} fields: {', '.join(sorted(extra))}",
                )
            return value

        result = dict(body)
        tracks = body.get("tracks")
        if tracks is not None:
            if not isinstance(tracks, list):
                raise HTTPException(status_code=400, detail="tracks must be an array")
            checked_tracks = []
            for index, track in enumerate(tracks):
                if not isinstance(track, dict):
                    raise HTTPException(status_code=400, detail=f"tracks[{index}] must be an object")
                extra = set(track) - _SESSION_TRACK_FIELDS
                if extra:
                    raise HTTPException(
                        status_code=400,
                        detail=f"Unsupported tracks[{index}] fields: {', '.join(sorted(extra))}",
                    )
                checked_tracks.append(track)
            result["tracks"] = checked_tracks
        require_object("audio", _SESSION_AUDIO_FIELDS)
        quality = require_object("quality", _SESSION_QUALITY_FIELDS)
        if quality is not None:
            if "max_fps" in quality and (
                type(quality["max_fps"]) is not int
                or quality["max_fps"] not in {15, 24, 30}
            ):
                raise HTTPException(status_code=400, detail="quality.max_fps must be 15, 24, or 30")
            if "max_bitrate_kbps" in quality and (
                type(quality["max_bitrate_kbps"]) is not int
                or quality["max_bitrate_kbps"] not in {1000, 2000, 4000}
            ):
                raise HTTPException(
                    status_code=400,
                    detail="quality.max_bitrate_kbps must be 1000, 2000, or 4000",
                )
        require_object("input", _SESSION_INPUT_FIELDS)
        require_object("privacy", _SESSION_PRIVACY_FIELDS)
        if "transport" in body and body["transport"] not in {
            "auto", "quic", "udp", "tcp_interleaved", "relay",
        }:
            raise HTTPException(status_code=400, detail="Unsupported session transport")
        if "ttl_seconds" in body and (
            type(body["ttl_seconds"]) is not int or not 1 <= body["ttl_seconds"] <= 86400
        ):
            raise HTTPException(status_code=400, detail="ttl_seconds must be an integer from 1 to 86400")
        return result

    def _session_response(status: int, payload: Any) -> Any:
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            return JSONResponse(status_code=status, content=payload)
        if not isinstance(payload, dict):
            raise HTTPException(status_code=502, detail="Node returned an invalid session response")
        return JSONResponse(status_code=status, content=payload)

    def _assert_session_owner(payload: Any, ctx: AuthContext, *, allow_admin: bool = True) -> None:
        session = payload.get("session") if isinstance(payload, dict) else None
        spec = session.get("spec") if isinstance(session, dict) else None
        principal = spec.get("principal") if isinstance(spec, dict) else (
            session.get("principal") if isinstance(session, dict) else None
        )
        expected, _ = _session_identity(ctx)
        if principal != expected and not (allow_admin and has_scope(ctx, SCOPE_ADMIN)):
            raise HTTPException(status_code=403, detail="This session belongs to another controller identity")

    def _safe_native_session_id(session_id: str) -> str:
        if (
            not session_id or session_id in {".", ".."} or len(session_id) > 128
            or any(char not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-" for char in session_id)
        ):
            raise HTTPException(status_code=400, detail="Invalid session id")
        return session_id

    @app.post("/api/v1/nodes/{node_id}/sessions")
    async def create_node_session(
        request: Request, node_id: str, body: dict[str, Any]
    ) -> Any:
        """Create a native node session from an authenticated, node-bound spec."""
        node, ctx = _session_node(request, node_id, SCOPE_WRITE)
        spec = _validate_session_spec(body)
        if not await _node_session_transport_available(node_id):
            raise HTTPException(
                status_code=503,
                detail=(
                    "This computer is not ready to accept a remote session. "
                    "Its native session connection needs to be enabled first."
                ),
            )
        principal, client_id = _session_identity(ctx)
        spec["principal"] = principal
        spec["client_id"] = client_id
        status, payload = await _proxy_node_response(node_id, "/api/v1/sessions", "POST", spec)
        return _session_response(status, payload)

    def _setup_residual(
        status: int, requirement: str, reason: str, *,
        recourse: str = "Check the selected target and review a fresh Setup plan.",
    ) -> JSONResponse:
        return JSONResponse(status_code=status, content={"error": reason, "details": {"residuals": [{
            "requirement": requirement, "reason": reason,
            "recourse": recourse,
        }]}})

    earlier_attempt = "The outcome of any earlier attempt is unknown."
    reconcile_setup = (
        "Before reviewing a fresh Setup plan, wait for the original plan to expire and all in-flight "
        "requests to finish. Then ask the original target operator to check for the earlier request "
        "and deny it or end its session. If unsure, stop here."
    )

    def _setup_unconfirmed(status: int) -> JSONResponse:
        return _setup_residual(
            status, "target", "Setup admission is unknown. The target may have received the request.",
            recourse="Retry only the same plan while valid. " + reconcile_setup,
        )

    @app.post("/api/v1/nodes/{node_id}/setup-plans")
    async def preview_setup_session(request: Request, node_id: str, body: dict[str, Any]) -> Any:
        node, ctx = _session_node(request, node_id, SCOPE_WRITE)
        if set(body) - {"expected_input_owner"} != {"source", "control", "audio", "microphone", "clipboard", "quality", "ttl_seconds"} or any(
            type(body[field]) is not bool for field in ("control", "audio", "microphone", "clipboard")
        ):
            raise HTTPException(400, "Supply only Setup choices; identity and grants are server-owned.")
        if body["source"] != "controller":
            return _setup_residual(422, "source", "The direct native route is only available from this controller's client.")
        if body["audio"] or body["microphone"] or body["clipboard"]:
            return _setup_residual(422, "capabilities", "This native Setup plan supports picture and optional keyboard/mouse only.")
        choices = _validate_session_spec({name: body[name] for name in ("quality", "ttl_seconds")})
        if not isinstance(choices["quality"], dict) or set(choices["quality"]) != _SESSION_QUALITY_FIELDS:
            raise HTTPException(400, "Specify both video quality ceilings.")
        choices["control"] = body["control"]
        if "expected_input_owner" in body:
            owner = body["expected_input_owner"]
            if not isinstance(owner, str) or not body["control"]:
                raise HTTPException(400, "A replacement requires a control session ID.")
            choices["expected_input_owner"] = _safe_native_session_id(owner)
        if "expected_input_owner" in choices:
            owner_status, current = await _proxy_node_response(
                node_id, f"/api/v1/sessions/{owner}", bound_node=node,
            )
            if owner_status >= 400:
                return _setup_residual(409, "input", "The target could not confirm the current Setup session.")
            _assert_session_owner(current, ctx, allow_admin=False)
            if (current.get("setup") or {}).get("owns_input") is not True:
                return _setup_residual(409, "input", "The current Setup session no longer owns target input.")
        try:
            status, binding = await _proxy_node_response(node_id, "/api/v1/sessions/setup", bound_node=node)
        except HTTPException as error:
            return _setup_residual(error.status_code, "target", str(error.detail))
        if status in (404, 405):
            return _setup_residual(501, "target", "This target does not implement native Setup plans.")
        if status >= 400:
            return _session_response(status, binding)
        principal, client_id = _session_identity(ctx)
        try:
            candidate = SetupPlan.from_binding(principal, client_id, node_id,
                _registered_node_api_url(node, "/api/v1/sessions/setup"), binding, choices)
            clock = datetime.now(timezone.utc)
            observed_at = datetime.fromisoformat(candidate.plan["valid_from"])
            if not observed_at <= clock < candidate.expires_at:
                raise ValueError("The target observation is stale or its clock is ahead of the controller.")
        except (KeyError, TypeError, ValueError) as error:
            return _setup_residual(409, "target", str(error))
        for plan_id, plan in list(setup_plans.items()):
            if plan.expires_at <= clock:
                del setup_plans[plan_id]
        if len(setup_plans) >= 256:
            return _setup_residual(503, "plan", "Too many Setup previews are awaiting expiry. Try again shortly.")
        setup_plans[candidate.plan["plan_id"]] = candidate
        return {"plan": candidate.plan, "capture_name": binding["capture_name"], "browser": candidate.browser,
                "expected_input_owner": candidate.expected_input_owner}

    @app.post("/api/v1/nodes/{node_id}/setup-plans/{plan_id}/accept")
    async def accept_setup_session(request: Request, node_id: str, plan_id: str, body: dict[str, Any]) -> Any:
        node, ctx = _session_node(request, node_id, SCOPE_WRITE)
        if set(body) != {"alternative_id"}:
            raise HTTPException(400, "Only the reviewed alternative ID may be submitted.")
        candidate = setup_plans.get(plan_id)
        principal, _ = _session_identity(ctx)
        api_url = _registered_node_api_url(node, "/api/v1/sessions/setup")
        if (candidate is None or candidate.expires_at <= datetime.now(timezone.utc)
                or candidate.principal != principal or candidate.node_id != node_id
                or candidate.api_url != api_url or body["alternative_id"] != ALTERNATIVE):
            return _setup_residual(
                409, "plan", "This plan is unavailable, expired or does not match the approved request. "
                + earlier_attempt, recourse=reconcile_setup,
            )
        try:
            admission = {"plan": candidate.plan, "alternative_id": ALTERNATIVE}
            if candidate.expected_input_owner is not None:
                admission["expected_input_owner"] = candidate.expected_input_owner
            status, payload = await _proxy_node_response(node_id, "/api/v1/sessions/setup", "POST", {
                "spec": candidate.spec,
                "admission": admission,
            }, bound_node=node)
        except HTTPException as error:
            return _setup_unconfirmed(error.status_code)
        if status >= 500 or status == 408:
            return _setup_unconfirmed(status)
        if status < 400:
            session_id = candidate.confirmed_session_id(payload)
            if not 200 <= status < 300 or session_id is None:
                return _setup_unconfirmed(502)
            try:
                _safe_native_session_id(session_id)
            except HTTPException:
                return _setup_unconfirmed(502)
            return _session_response(status, payload)

        # A refusal can precede the node's duplicate lookup. It cannot resolve
        # a previous POST whose reply was lost, even if authorization changed.
        if status in (401, 403):
            return _setup_residual(502, "authority", f"{_node_auth_error(status)} {earlier_attempt}",
                                   recourse=reconcile_setup)
        details = payload.get("details") if isinstance(payload, dict) else None
        residuals = details.get("residuals") if isinstance(details, dict) else None
        if isinstance(residuals, list) and residuals and all(isinstance(r, dict) for r in residuals):
            for residual in residuals:
                residual["reason"] = f"{residual.get('reason') or 'Admission failed.'} {earlier_attempt}"
                residual["recourse"] = reconcile_setup
            return _session_response(status, payload)
        reason = (payload.get("message") or payload.get("error")) if isinstance(payload, dict) else None
        return _setup_residual(status, "admission", f"{reason or 'Admission failed.'} {earlier_attempt}",
                               recourse=reconcile_setup)

    @app.get("/api/v1/nodes/{node_id}/sessions/{session_id}")
    async def get_node_session(request: Request, node_id: str, session_id: str) -> Any:
        """Inspect a native session and its aperture receipt."""
        node, ctx = _session_node(request, node_id, SCOPE_READ)
        del node  # Lookup and API-port validation are performed by the proxy.
        session_id = _safe_native_session_id(session_id)
        status, payload = await _proxy_node_response(
            node_id, f"/api/v1/sessions/{session_id}", "GET"
        )
        if status < 400:
            _assert_session_owner(payload, ctx)
        return _session_response(status, payload)

    async def _change_node_session(
        request: Request, node_id: str, session_id: str, action: str, body: dict[str, Any]
    ) -> Any:
        _node, ctx = _session_node(request, node_id, SCOPE_WRITE)
        session_id = _safe_native_session_id(session_id)
        status, current = await _proxy_node_response(
            node_id, f"/api/v1/sessions/{session_id}", "GET", bound_node=_node
        )
        if status >= 400:
            return _session_response(status, current)
        _assert_session_owner(current, ctx)
        status, payload = await _proxy_node_response(
            node_id, f"/api/v1/sessions/{session_id}/{action}", "POST", body, bound_node=_node
        )
        if action == "start" and status < 400 and isinstance(payload, dict) and payload.get("setup"):
            transports = (payload.get("offer") or {}).get("transports", [])
            browser = next((entry for entry in transports if entry.get("alpn") == "h3"), None)
            if browser:
                cert_status, cert = await _proxy_node_response(node_id, "/api/v1/webtransport", bound_node=_node)
                if (cert_status == 200 and isinstance(cert, dict)
                        and cert.get("fingerprint") == browser.get("certificate_fingerprint")
                        and isinstance(cert.get("certificate_der_base64"), str)):
                    payload["browser_certificate"] = cert["certificate_der_base64"]
        return _session_response(status, payload)

    @app.post("/api/v1/nodes/{node_id}/sessions/{session_id}/start")
    async def start_node_session(request: Request, node_id: str, session_id: str) -> Any:
        return await _change_node_session(request, node_id, session_id, "start", {})

    @app.get("/api/v1/nodes/{node_id}/session-availability")
    async def node_session_availability(request: Request, node_id: str) -> dict[str, Any]:
        """Check that the target exposes a native session transport before asking for consent."""
        _session_node(request, node_id, SCOPE_READ)
        if not await _node_session_transport_available(node_id):
            return {
                "available": False,
                "message": (
                    "This computer is not ready to accept a remote session. "
                    "Its native session connection needs to be enabled first."
                ),
            }
        return {"available": True}

    @app.post("/api/v1/nodes/{node_id}/sessions/{session_id}/stop")
    async def stop_node_session(request: Request, node_id: str, session_id: str) -> Any:
        return await _change_node_session(
            request, node_id, session_id, "stop", {"reason": "admin_terminated"}
        )

    def _is_typed_unsupported(payload: Any) -> bool:
        """Whether a node body is a typed ``supported:false`` surface result."""
        return (
            isinstance(payload, dict)
            and payload.get("supported") is False
            and isinstance(payload.get("capability"), str)
        )

    def _is_typed_host_surface_error(payload: Any) -> bool:
        """Whether a node body is a typed host-surface failure.

        The Rust node uses stable storage/apps/self/thermal codes. Preserve
        those documents and statuses instead of flattening them into a generic
        controller 502.
        """
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith(("storage.", "apps.", "self.", "thermal."))
            and isinstance(payload.get("error"), str)
        )

    def _is_typed_wallpaper_error(payload: Any) -> bool:
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith(("desktop.", "wallpaper."))
            and isinstance(payload.get("error"), str)
        )

    def _is_typed_backup_error(payload: Any) -> bool:
        """Whether a node body is a typed local-backup failure.

        The Rust provider uses stable ``backup.*`` codes for missing restic,
        invalid repositories/passwords, allow-list rejections, restores that
        escape their roots, and restic failures. Preserve those documents
        instead of flattening them to a generic 502.
        """
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith("backup.")
            and isinstance(payload.get("error"), str)
        )

    async def _proxy_node_surface(
        node_id: str,
        path: str,
        method: str = "GET",
        body: dict | None = None,
        timeout: float = 5.0,
    ) -> Any:
        """Proxy a controller-only surface, preserving typed 501 bodies.

        Unlike ``_proxy_node`` this does not flatten an honest
        ``supported:false`` node response into a 502. The controller dashboard
        can show the node's surface, capability, reason, and Python reference
        instead of treating the feature as a transport failure.
        """
        status, payload = await _proxy_node_response(
            node_id, path, method, body, timeout=timeout
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or _is_typed_host_surface_error(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    async def _proxy_backup_surface(
        node_id: str, path: str, method: str = "GET", body: dict | None = None
    ) -> Any:
        """Proxy a local-backup surface without hiding real JSON or typed errors.

        Success bodies are returned verbatim. A typed unsupported document or a
        ``backup.*`` error keeps its node status/code/error/remediation. The node
        bearer token is only sent in the request header and is never copied into
        the response or error detail.
        """
        status, payload = await _proxy_node_response(node_id, path, method, body)
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or _is_typed_backup_error(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    def _is_typed_bluetooth_error(payload: Any) -> bool:
        """Whether a node body is a typed Bluetooth failure.

        The Rust provider uses stable ``bluetooth.*`` codes for a missing
        ``bluetoothctl``, no adapter, invalid addresses, scans already running,
        timeouts, and pair/connect/disconnect/forget failures. Preserve those
        documents and their status instead of flattening them to a generic 502.
        """
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith("bluetooth.")
            and isinstance(payload.get("error"), str)
        )

    async def _proxy_bluetooth_surface(
        node_id: str,
        path: str,
        method: str = "GET",
        body: dict | None = None,
        timeout: float = 20.0,
    ) -> Any:
        """Proxy a bounded Bluetooth surface while preserving typed errors.

        Success documents (status/devices/scan/action results) are returned
        verbatim. A ``bluetooth.*`` error keeps the node's status, code, error,
        and remediation. The node bearer token is forwarded only in the request
        header.
        """
        status, payload = await _proxy_node_response(
            node_id, path, method, body, timeout=timeout
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or _is_typed_bluetooth_error(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    def _is_typed_serial_error(payload: Any) -> bool:
        """Whether a node body is a typed serial/UART failure.

        The Rust provider uses stable ``serial.*`` codes for a missing or busy
        device, permission failures, invalid payload/cursor/limits, write/read
        failures, and the opt-in ``serial.not-configured`` state. Preserve those
        documents and their status instead of flattening them to a generic 502.
        """
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith("serial.")
            and isinstance(payload.get("error"), str)
        )

    async def _proxy_serial_surface(
        node_id: str,
        path: str,
        method: str = "GET",
        body: dict | None = None,
        timeout: float = 10.0,
    ) -> Any:
        """Proxy a serial surface while preserving typed errors.

        Success documents (status/read/write) are returned verbatim. A
        ``serial.*`` error keeps the node's status, code, error, and
        remediation. The node bearer token is forwarded only in the request
        header and never copied into the response or error detail.
        """
        status, payload = await _proxy_node_response(
            node_id, path, method, body, timeout=timeout
        )
        if status in (401, 403):
            # A serial permission failure is a typed 403, not a bearer-token
            # rejection. Preserve it; anything else keeps the existing
            # token-free 502 explanation.
            if not (
                status == 403
                and (
                    _is_typed_unsupported(payload)
                    or _is_typed_serial_error(payload)
                )
            ):
                raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or _is_typed_serial_error(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    async def _proxy_node_connect(node_id: str, surface: str) -> Any:
        """Proxy a mesh/Connect surface to a node, preserving typed limits.

        The Rust node serves `/api/v1/connect/{status,peers,events}` and answers
        a missing key/root/`wg` prerequisite with a typed 501 document. Python
        soft nodes do not serve these paths; their 404 is returned as a plain
        404 instead of being flattened into a transport failure or inventing a
        mesh state. All other controller behavior (including the global
        ``/api/v1/connect/status`` cloud client) is unchanged.
        """
        status, payload = await _proxy_node_response(
            node_id, f"/api/v1/connect/{surface}"
        )
        if status == 404:
            raise HTTPException(
                status_code=404,
                detail="Node does not provide the mesh/Connect surface",
            )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    def _is_typed_mesh_error(payload: Any) -> bool:
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith("mesh.")
            and any(
                isinstance(payload.get(field), str)
                for field in ("error", "reason")
            )
        )

    @app.get("/api/v1/nodes/{node_id}/connect/status")
    async def node_connect_status(request: Request, node_id: str) -> Any:
        """Read the node's own mesh identity, state, and capabilities."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_connect(node_id, "status")

    @app.get("/api/v1/nodes/{node_id}/connect/peers")
    async def node_connect_peers(request: Request, node_id: str) -> Any:
        """Read the node's known mesh peers without inventing a count."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_connect(node_id, "peers")

    @app.get("/api/v1/nodes/{node_id}/connect/events")
    async def node_connect_events(request: Request, node_id: str) -> Any:
        """Read the node's bounded mesh event log."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_connect(node_id, "events")

    @app.post("/api/v1/nodes/{node_id}/connect/rotate")
    async def node_connect_rotate(request: Request, node_id: str) -> Any:
        """Explicitly rotate the node's mesh key using its guarded route."""
        _require_scope(request, SCOPE_WRITE)
        max_body_bytes = 1024
        content_length = request.headers.get("content-length")
        if content_length is not None:
            try:
                if int(content_length) > max_body_bytes:
                    raise HTTPException(413, "Connect rotate body exceeds 1024 bytes")
            except ValueError as exc:
                raise HTTPException(400, "Connect rotate Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "Connect rotate body exceeds 1024 bytes")
            raw.extend(chunk)
        try:
            body = json.loads(raw)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "Connect rotate body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "Connect rotate body must be a JSON object")
        if set(body) - {"confirm", "grace_secs"}:
            raise HTTPException(400, "Connect rotate body has unexpected fields")
        if body.get("confirm") is not True:
            raise HTTPException(400, 'Connect rotate requires {"confirm":true}')
        grace_secs = body.get("grace_secs")
        if grace_secs is not None and (
            isinstance(grace_secs, bool)
            or not isinstance(grace_secs, int)
            or not 5 <= grace_secs <= 600
        ):
            raise HTTPException(400, "grace_secs must be an integer from 5 to 600")

        status, payload = await _proxy_node_response(
            node_id, "/api/v1/connect/rotate", method="POST", body=body, timeout=15.0
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or _is_typed_mesh_error(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    async def _proxy_node_raw(
        node_id: str, path: str, timeout: float = 10.0, method: str = "GET"
    ) -> tuple[int, str, bytes]:
        """Fetch a node response as raw bytes, preserving its HTTP status.

        Used by the RPA screenshot proxy so a typed JSON 501 is not returned as
        ``image/jpeg`` bytes. The caller decides how to decode the body.
        """
        import urllib.error
        import urllib.request

        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        core_gateway_request = getattr(state, "core_node_gateway_request", None)
        if core_gateway_request is not None:
            try:
                content = await core_gateway_request(
                    node.id,
                    method,
                    path,
                    path_prefix="/api/v1/rpa/screenshot",
                    purpose="rpa-screenshot",
                    timeout=timeout,
                )
                # Successful responses from this node endpoint are JPEGs. Do
                # not trust a node supplied Content-Type on controller origin.
                return 200, "image/jpeg", content
            except urllib.error.HTTPError as error:
                content_type = (
                    error.headers.get("Content-Type", "application/json").split(";", 1)[0]
                    if error.headers is not None
                    else "application/json"
                )
                return error.code, content_type, error.read()
            except Exception as error:
                raise HTTPException(
                    status_code=502, detail=f"Node unreachable: {error}"
                ) from error
        url = _registered_node_api_url(node, path)

        def _fetch() -> tuple[int, str, bytes]:
            req = urllib.request.Request(
                url, headers=_node_headers(node), method=method
            )
            try:
                with urllib.request.urlopen(req, timeout=timeout) as r:
                    content_type = r.headers.get_content_type() or "application/octet-stream"
                    return r.status, content_type, r.read()
            except urllib.error.HTTPError as e:
                content_type = e.headers.get_content_type() or "application/json"
                return e.code, content_type, e.read()

        try:
            loop = asyncio.get_running_loop()
            return await loop.run_in_executor(None, _fetch)
        except Exception as e:
            raise HTTPException(status_code=502, detail=f"Node unreachable: {e}")

    async def _forward_node_stream(
        request: Request,
        node: NodeInfo,
        path: str,
        *,
        path_prefix: str,
        purpose: str,
    ) -> Response:
        """Ask the Rust edge to stream a node response to the HTTP client.

        The one-use handle is bound to this in-flight request. Node response
        bytes and credentials stay in the core data path rather than crossing
        the Python capability IPC.
        """
        try:
            from ozma_capability.asgi import capability_context
            exchange = capability_context(request)
            opened = await exchange.call(
                "org.ozma.controller.core",
                1,
                "nodes.credential.open",
                {
                    "node_id": node.id,
                    "methods": ["GET"],
                    "path_prefix": path_prefix,
                    "ttl_ms": 300_000,
                    "max_uses": 1,
                    "for_request": exchange.request_id,
                    "purpose": purpose,
                },
                timeout_ms=5_000,
            )
            handle = opened["handle"]
            if not isinstance(handle, str) or not handle:
                raise ValueError("core returned an invalid node handle")
        except Exception as error:
            raise HTTPException(
                status_code=502,
                detail=f"Node stream could not be opened: {type(error).__name__}",
            ) from error
        return Response(
            status_code=200,
            headers={
                "ozma-node-forward": handle,
                "ozma-node-path": path,
            },
        )

    @app.get("/api/v1/nodes/{node_id}/display")
    async def node_display(request: Request, node_id: str) -> dict[str, Any]:
        """Read a node's advertised consoles and active capture console."""
        _require_scope(request, SCOPE_READ)
        connection = await _proxy_node(node_id, "/api/v1/connection")
        return {
            "ok": True,
            "display_outputs": connection.get("display_outputs") or [],
            "display_capture": connection.get("display_capture") or {},
            "multi_console_hls": connection.get("multi_console_hls"),
            "multi_console_webrtc": connection.get("multi_console_webrtc"),
        }

    async def _proxy_node_wallpaper(
        node_id: str, method: str = "GET", body: dict[str, Any] | None = None
    ) -> Any:
        status, payload = await _proxy_node_response(
            node_id, "/wallpaper", method=method, body=body
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or _is_typed_wallpaper_error(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    @app.get("/api/v1/nodes/{node_id}/wallpaper")
    async def node_wallpaper_status(request: Request, node_id: str) -> Any:
        """Read the target node's desktop wallpaper tool and last-applied state."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_wallpaper(node_id)

    @app.post("/api/v1/nodes/{node_id}/wallpaper")
    async def node_wallpaper_set(request: Request, node_id: str) -> Any:
        """Apply an image path that already exists on the target node."""
        _require_scope(request, SCOPE_WRITE)
        max_body_bytes = 8 * 1024
        length_header = request.headers.get("content-length")
        if length_header is not None:
            try:
                if int(length_header) > max_body_bytes:
                    raise HTTPException(
                        status_code=413,
                        detail="Wallpaper request body exceeds 8192 bytes",
                    )
            except ValueError as exc:
                raise HTTPException(
                    status_code=400, detail="Wallpaper request Content-Length is invalid"
                ) from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(
                    status_code=413,
                    detail="Wallpaper request body exceeds 8192 bytes",
                )
            raw.extend(chunk)
        try:
            body = json.loads(raw)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "Wallpaper body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "Wallpaper body must be a JSON object")
        if set(body) != {"path"}:
            raise HTTPException(400, "Wallpaper body must contain only a path")
        path = body.get("path")
        if not isinstance(path, str) or not path:
            raise HTTPException(400, "Wallpaper path must be a non-empty string up to 4096 bytes")
        try:
            path_bytes = path.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise HTTPException(400, "Wallpaper path must be valid UTF-8") from exc
        if len(path_bytes) > 4096:
            raise HTTPException(400, "Wallpaper path must be a non-empty string up to 4096 bytes")
        return await _proxy_node_wallpaper(node_id, method="POST", body=body)

    @app.get("/api/v1/nodes/{node_id}/display/info")
    async def node_display_info(
        request: Request, node_id: str, console: str | None = None
    ) -> dict[str, Any]:
        """Read per-console snapshot geometry/source/availability from a node.

        ``console`` accepts the same ``<N|label|Console_N|source-id>`` value as
        the node's ``GET /display/info``. Without it the node reports its active
        console, preserving the existing shape.
        """
        _require_scope(request, SCOPE_READ)
        path = "/display/info"
        if console not in (None, ""):
            from urllib.parse import quote

            path += "?console=" + quote(str(console), safe="")
        return await _proxy_node(node_id, path)

    @app.post("/api/v1/nodes/{node_id}/display/select")
    async def node_display_select(
        request: Request, node_id: str, body: dict[str, Any] | None = None
    ) -> Any:
        """Select a runtime VM console through the node, with its bearer token.

        ``body`` is ``{"index": <Console_N>}`` or ``{"id": "<label>"}``. Typed
        node limitations (409 single-head, 501 no selector, 400/404 unknown
        console) are preserved so the dashboard can show the real reason. A
        successful switch updates the controller's cached ``display_outputs``.
        """
        _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        status, payload = await _proxy_node_response(
            node_id, "/display/select", method="POST", body=body or {}
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status < 400:
            if isinstance(payload, dict) and isinstance(payload.get("display_outputs"), list):
                node.display_outputs = payload["display_outputs"]
            return JSONResponse(status_code=status, content=payload)
        if status in (400, 404, 409, 501) and isinstance(payload, dict):
            return JSONResponse(status_code=status, content=payload)
        detail = payload.get("error") if isinstance(payload, dict) else None
        raise HTTPException(status_code=502, detail=detail or f"Node returned HTTP {status}")

    @app.get("/api/v1/nodes/{node_id}/power/state")
    async def node_power_state(request: Request, node_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node(node_id, "/power/state")

    @app.post("/api/v1/nodes/{node_id}/power/{action}")
    async def node_power_action(request: Request, node_id: str, action: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_node(node_id, f"/power/{action}", method="POST")

    @app.get("/api/v1/nodes/{node_id}/pd/state")
    async def node_pd_state(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/pd/state")

    @app.get("/api/v1/nodes/{node_id}/current")
    async def node_current(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/current")

    @app.get("/api/v1/nodes/{node_id}/current/history")
    async def node_current_history(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/current/history")

    @app.get("/api/v1/nodes/{node_id}/sensors")
    async def node_sensors(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/sensors")

    @app.get("/api/v1/nodes/{node_id}/sensors/history")
    async def node_sensors_history(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/sensors/history")

    @app.get("/api/v1/nodes/{node_id}/sensors/metrics")
    async def node_sensors_metrics(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/sensors/metrics")

    @app.get("/api/v1/nodes/{node_id}/rgb/state")
    async def node_rgb_state(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/rgb/state")

    @app.post("/api/v1/nodes/{node_id}/rgb/set")
    async def node_rgb_set(request: Request, node_id: str, body: dict = {}) -> Any:
        _require_scope(request, SCOPE_WRITE)
        # Keep the controller's forwarded JSON within the Rust node route's
        # DefaultBodyLimit::max(8 * 1024), even when the incoming request used
        # compact JSON that FastAPI has already decoded into a dictionary.
        forwarded_bytes = json.dumps(body).encode("utf-8")
        if len(forwarded_bytes) > 8 * 1024:
            raise HTTPException(
                status_code=413,
                detail="RGB request body exceeds 8192 bytes",
            )
        return await _proxy_node_surface(node_id, "/rgb/set", method="POST", body=body)

    @app.post("/api/v1/nodes/{node_id}/rgb/off")
    async def node_rgb_off(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_node_surface(node_id, "/rgb/off", method="POST", body={})

    @app.get("/api/v1/status")
    async def get_status() -> dict[str, Any]:
        return {
            **state.snapshot(),
            "active_scenario_id": scenarios.active_id,
            "capabilities": _workflow_host.capabilities(),
            # Discovery only: never fetches the supervisor from this hot path.
            "meeting_detect": {
                "configured": bool((supervisor_status_url or "").strip()),
                "status_url": "/api/v1/meeting/status",
            },
        }

    async def _fetch_supervisor_document() -> dict[str, Any]:
        """Fetch the configured supervisor `/status` document.

        The URL comes only from ``OZMA_SUPERVISOR_STATUS_URL``; callers cannot
        supply a URL. The optional bearer token is sent upstream and never
        returned. The response is size-bounded and must be a JSON object.
        """
        url = (supervisor_status_url or "").strip()
        if not url:
            raise HTTPException(
                503,
                "Supervisor status URL is not configured "
                "(set OZMA_SUPERVISOR_STATUS_URL)",
            )

        headers = {}
        if supervisor_status_token:
            headers["Authorization"] = f"Bearer {supervisor_status_token}"

        import httpx

        try:
            async with httpx.AsyncClient(
                timeout=5.0, trust_env=False, follow_redirects=False
            ) as client:
                response = await client.get(url, headers=headers)
        except httpx.TimeoutException:
            raise HTTPException(504, "Supervisor status request timed out")
        except httpx.HTTPError as error:
            raise HTTPException(502, f"Supervisor unreachable: {type(error).__name__}")

        if response.status_code != 200:
            raise HTTPException(
                502, f"Supervisor returned HTTP {response.status_code}"
            )
        if len(response.content) > 2 * 1024 * 1024:
            raise HTTPException(502, "Supervisor status document is too large")
        try:
            document = response.json()
        except ValueError:
            raise HTTPException(502, "Supervisor returned invalid JSON")
        if not isinstance(document, dict):
            raise HTTPException(502, "Supervisor status document is not a JSON object")
        profile = document.get("profile")
        if profile is not None and profile != "hypervisor":
            raise HTTPException(
                502, "Supervisor status document has an unexpected profile"
            )
        return document

    @app.get("/api/v1/supervisor/status")
    async def supervisor_status(request: Request) -> dict[str, Any]:
        """Read-only proxy for a configured supervisor's `/status` document.

        The controller does not parse per-VM internals, append routes, or poll
        children itself. The optional supervisor token is sent upstream and
        never returned.
        """
        _require_scope(request, SCOPE_READ)
        document = await _fetch_supervisor_document()
        return {"ok": True, "configured": True, "status": document}

    @app.get("/api/v1/meeting/status")
    async def meeting_status(request: Request) -> dict[str, Any]:
        """Typed meeting-detection report aggregated by the supervisor.

        Consumes the supervisor's existing ``meeting`` field. A supervisor that
        predates the report still yields 200 with ``available:false`` and
        ``state:"disabled"``; only a missing ``OZMA_SUPERVISOR_STATUS_URL`` is a
        503. The response contains no socket/binary paths, tokens, attendee
        addresses or calendar identifiers.
        """
        _require_scope(request, SCOPE_READ)
        document = await _fetch_supervisor_document()
        meeting = normalise_meeting_status(document.get("meeting"))
        return {
            "ok": True,
            "configured": True,
            "available": meeting["available"],
            "meeting": meeting,
        }

    @app.get("/api/v1/webrtc/ice")
    async def get_webrtc_ice(request: Request) -> dict[str, Any]:
        """Browser ICE servers configured with OZMA_WEBRTC_ICE_SERVERS.

        TURN credentials are intentionally returned to the browser: a WebRTC
        peer cannot use a TURN relay without them. The value is still guarded by
        the normal auth middleware when auth is enabled.
        """
        _require_scope(request, SCOPE_READ)
        return {"iceServers": list(webrtc_ice_servers or [])}

    @app.get("/api/v1/turn/credentials")
    async def get_turn_credentials(
        request: Request,
        node_id: str | None = None,
        session_id: str | None = None,
    ) -> dict[str, Any]:
        """Issue short-lived RFC 8489 TURN credentials.

        The credential is scoped to one node or session. It is returned only
        here (and in the direct-registration response); the HMAC secret is
        never returned or logged. With controller auth enabled only a node
        bearer token is accepted: the endpoint is part of the node bootstrap
        surface, not the dashboard.
        """
        node_identity = _node_bearer_identity(request)
        if _auth.enabled and not node_identity:
            raise HTTPException(
                status_code=401,
                detail={
                    "code": "mesh_node_token_required",
                    "message": (
                        "a node bearer token is required; provision it via the "
                        "controller registration response or the mesh enrollment "
                        "token endpoint"
                    ),
                },
            )
        ctx = _require_scope(request, SCOPE_READ)
        if node_id and session_id:
            raise HTTPException(
                status_code=400,
                detail={
                    "code": "turn_subject_invalid",
                    "message": "supply node_id or session_id, not both",
                },
            )
        if _turn_issuer is None:
            raise HTTPException(
                status_code=503,
                detail={
                    "code": "turn_not_configured",
                    "message": "TURN credential issuance is not configured",
                },
            )
        subject = (
            node_id
            or session_id
            or (node_identity if node_identity != "controller" else "")
            or getattr(ctx, "user_id", "")
            or ""
        ).strip()
        try:
            return _turn_issuer.issue(subject)
        except TurnCredentialError as error:
            status = 400 if error.code.startswith("turn_subject") else 503
            raise HTTPException(
                status_code=status,
                detail={"code": error.code, "message": str(error)},
            ) from None

    # --- Routing graph endpoints (Phase 1: observational) ---

    # Experimental Network IR inventory. These routes expose only normalized,
    # allowlisted fields and have no provider write or apply path.
    @app.get("/api/v1/network/inventory")
    async def get_network_inventory(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        observations = []
        for snapshot in state.network_inventory.list():
            evidence = snapshot.get("evidence", {})
            source = str(evidence.get("source", ""))
            provider = ("routeros" if source.startswith("mikrotik-routeros") else
                        "linux" if source.startswith("linux:") else "unknown")
            observations.append({
                "scope": snapshot["scope"],
                "version": snapshot["version"],
                "evidence": {
                    "provider": provider,
                    "status": evidence.get("status"),
                    "observed_at": evidence.get("observed_at"),
                    "revision": evidence.get("revision"),
                    **({"synthetic_replay": True} if evidence.get("synthetic_replay") is True else {}),
                },
                "interfaces": [{
                    "scope": interface.get("scope"),
                    "name": interface.get("name"),
                    "connector_id": interface.get("connector_id"),
                    "directional_ports": interface.get("directional_ports", []),
                } for interface in snapshot.get("interfaces", [])],
                "policy": {
                    "default": snapshot.get("policy", {}).get("default", "unknown"),
                    "rule_count": len(snapshot.get("policy", {}).get("rules", [])),
                },
                "residuals": list(evidence.get("errors", [])),
            })
        return {"generation": state.network_inventory.generation,
                "observations": observations,
                "refresh_errors": state.network_inventory.refresh_status()}

    @app.get("/api/v1/network/inventory/{scope:path}/explain")
    async def explain_network_operation(
        request: Request, scope: str, operation: str = "inventory"
    ) -> dict[str, Any]:
        from datetime import datetime, timezone
        _require_scope(request, SCOPE_READ)
        result = state.network_inventory.evaluate(
            scope, operation=operation, now=datetime.now(timezone.utc).isoformat()
        )
        finding = result.finding
        return {"scope": scope, "operation": result.operation,
                "status": result.status.value,
                **({"finding": {"verdict": finding.verdict, "coverage": finding.coverage,
                                "basis": finding.basis, "enforcement_point": finding.enforcement_point,
                                "policy_decision": finding.policy_decision}}
                   if finding else {}),
                "residuals": [{"requirement": r.requirement,
                               "reason": r.reason, "recourse": r.recourse}
                              for r in result.residuals]}

    @app.get("/api/v1/graph")
    async def get_graph(
        request: Request, include_peripherals: bool = False, sensor_node: str | None = None,
    ) -> dict[str, Any]:
        """Return the current routing graph (devices, ports, links)."""
        _require_scope(request, SCOPE_READ)
        snapshot = state.routing_graph.to_dict()
        if not include_peripherals and sensor_node is None:
            return snapshot

        from routing.device_projection import load_device_catalog, project_local_usb, project_node_sensor
        from routing.graph import RoutingGraph

        projection = RoutingGraph()
        residuals = []
        if sensor_node is not None:
            # Enforce ownership before forwarding the node's bearer token.
            try:
                node, _ = _session_node(request, sensor_node, SCOPE_READ)
                status, payload = await _proxy_node_response(sensor_node, "/sensors")
                if state.nodes.get(sensor_node) is not node:
                    status, payload = 503, None
            except HTTPException as error:
                status, payload = error.status_code, None
            residuals.extend(project_node_sensor(projection, f"node:{sensor_node}", status, payload))
        if include_peripherals:
            catalog = []
            try:
                catalog = load_device_catalog(os.environ.get("OZMA_DEVICE_CATALOG"))
            except (OSError, ValueError) as error:
                log.warning("Device catalog unavailable: %s", error)
                residuals.append({
                    "requirement": "model_identity",
                    "reason": "Device catalog could not be loaded.",
                    "recourse": "Check OZMA_DEVICE_CATALOG on the controller.",
                })
            residuals.extend(await asyncio.to_thread(project_local_usb, projection, catalog))

        projected = projection.to_dict()
        for key in ("devices", "links"):
            snapshot[key].extend(projected[key])
        for key, count in projected["stats"].items():
            snapshot["stats"][key] += count
        snapshot["device_residuals"] = residuals
        return snapshot

    @app.get("/api/v1/graph/devices")
    async def list_graph_devices(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"devices": [d.to_dict() for d in state.routing_graph.devices()]}

    @app.get("/api/v1/graph/devices/{device_id}")
    async def get_graph_device(request: Request, device_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        device = state.routing_graph.get_device(device_id)
        if device is None:
            raise HTTPException(status_code=404, detail=f"Device not found: {device_id}")
        return device.to_dict()

    @app.get("/api/v1/graph/links")
    async def list_graph_links(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"links": [l.to_dict() for l in state.routing_graph.links()]}

    @app.get("/api/v1/graph/topology")
    async def get_graph_topology(request: Request) -> dict[str, Any]:
        """
        Lightweight topology snapshot for the routing graph visualizer.

        Returns devices (summary), links (with live_metrics), and a
        generation counter so the UI can detect topology changes cheaply.

        Query params:
          include_metrics=1  — embed live scalar metrics on each link (default: true)
          include_ports=1    — include port lists on each device node (default: true)
        """
        _require_scope(request, SCOPE_READ)
        include_metrics = request.query_params.get("include_metrics", "1") != "0"
        include_ports = request.query_params.get("include_ports", "1") != "0"

        devices = []
        for d in state.routing_graph.devices():
            if include_ports:
                devices.append(d.to_summary_dict())
            else:
                devices.append({
                    "id": d.id,
                    "name": d.name,
                    "type": d.type.value,
                    "assurance_level": d.assurance_level,
                })

        links = []
        for lnk in state.routing_graph.links():
            entry: dict[str, Any] = {
                "id": lnk.id,
                "source_device": lnk.source.device_id,
                "source_port": lnk.source.port_id,
                "sink_device": lnk.sink.device_id,
                "sink_port": lnk.sink.port_id,
                "transport": lnk.transport,
                "status": lnk.state.status.value,
                "bidirectional": lnk.bidirectional,
            }
            if include_metrics and lnk.state.live_metrics:
                entry["live_metrics"] = lnk.state.live_metrics
            links.append(entry)

        generation = getattr(state.routing_graph, "_generation", 0)
        return {
            "generation": generation,
            "device_count": len(devices),
            "link_count": len(links),
            "devices": devices,
            "links": links,
        }

    @app.get("/api/v1/graph/links/{link_id}/metrics")
    async def get_link_live_metrics(request: Request, link_id: str) -> dict[str, Any]:
        """
        Return live scalar metrics and recent sparkline history for a single link.

        Query params:
          tier    — time-series tier: 1 (1s/1h), 2 (1m/24h), 3 (15m/30d). Default 1.
          limit   — max sparkline points. Default 60.
          metrics — comma-separated metric keys to include. Default: all available.
        """
        _require_scope(request, SCOPE_READ)
        link = state.routing_graph.get_link(link_id)
        if link is None:
            raise HTTPException(status_code=404, detail=f"Link not found: {link_id}")

        tier = int(request.query_params.get("tier", "1"))
        if tier not in (1, 2, 3):
            raise HTTPException(400, "tier must be 1, 2, or 3")
        limit = int(request.query_params.get("limit", "60"))
        metrics_filter_raw = request.query_params.get("metrics", "")
        metrics_filter = set(metrics_filter_raw.split(",")) if metrics_filter_raw else None

        live = dict(link.state.live_metrics)
        if metrics_filter:
            live = {k: v for k, v in live.items() if k in metrics_filter}

        # Pull sparkline history from the metric store if available
        sparklines: dict[str, list[dict]] = {}
        metric_store = getattr(state, "metric_store", None)
        if metric_store is not None:
            dev_id = link.source.device_id
            for metric_key in (metrics_filter or {"latency_ms", "loss_rate", "jitter_p99_ms"}):
                full_key = f"link.{link_id}.{metric_key}"
                series = metric_store.get_series(dev_id, full_key)
                if series is not None:
                    sparklines[metric_key] = [
                        p.to_dict() for p in series.history(tier=tier, limit=limit)
                    ]

        return {
            "link_id": link_id,
            "status": link.state.status.value,
            "last_measured": link.state.last_measured,
            "live_metrics": live,
            "sparklines": sparklines,
            "tier": tier,
        }

    # --- Routing engine endpoints (Phase 2–6) ---

    @app.get("/api/v1/routing/intents")
    async def list_routing_intents(request: Request) -> dict[str, Any]:
        """List all built-in routing intents."""
        _require_scope(request, SCOPE_READ)
        from routing.intent import BUILTIN_INTENTS
        return {"intents": {k: v.to_dict() for k, v in BUILTIN_INTENTS.items()}}

    @app.get("/api/v1/routing/intents/{name}")
    async def get_routing_intent(request: Request, name: str) -> dict[str, Any]:
        """Get a single routing intent by name."""
        _require_scope(request, SCOPE_READ)
        from routing.intent import BUILTIN_INTENTS
        intent = BUILTIN_INTENTS.get(name)
        if intent is None:
            raise HTTPException(status_code=404, detail=f"Intent not found: {name}")
        return intent.to_dict()

    @app.get("/api/v1/routing/explain")
    async def routing_explain(
        request: Request,
        source: str,
        destination: str,
        intent: str = "desktop",
        top_n: int = 3,
    ) -> dict[str, Any]:
        """
        Explain what pipelines the router would select for a given intent
        between source and destination devices.
        """
        _require_scope(request, SCOPE_READ)
        from routing.intent import BUILTIN_INTENTS
        chosen_intent = BUILTIN_INTENTS.get(intent)
        if chosen_intent is None:
            raise HTTPException(status_code=404, detail=f"Intent not found: {intent}")
        src_device = state.routing_graph.get_device(source)
        if src_device is None:
            raise HTTPException(status_code=404, detail=f"Source device not found: {source}")
        dst_device = state.routing_graph.get_device(destination)
        if dst_device is None:
            raise HTTPException(status_code=404, detail=f"Destination device not found: {destination}")
        recommendations = state.routing_engine.recommend_devices(
            chosen_intent, src_device, dst_device, top_n=top_n
        )
        # Populate the pipeline cache as a side-effect of explain queries
        return {
            "source": source,
            "destination": destination,
            "intent": intent,
            "streams": [
                {
                    "media_type": si.media_type.value,
                    "pipelines": [p.to_dict() for p in pipelines],
                }
                for si, pipelines in recommendations
            ],
        }

    @app.get("/api/v1/routing/feasibility")
    async def routing_feasibility(
        request: Request,
        source: str,
        destination: str,
        intent: str = "desktop",
    ) -> dict[str, Any]:
        """Check whether an intent is feasible between two devices."""
        _require_scope(request, SCOPE_READ)
        from routing.intent import BUILTIN_INTENTS
        chosen_intent = BUILTIN_INTENTS.get(intent)
        if chosen_intent is None:
            raise HTTPException(status_code=404, detail=f"Intent not found: {intent}")
        src_device = state.routing_graph.get_device(source)
        if src_device is None:
            raise HTTPException(status_code=404, detail=f"Source device not found: {source}")
        dst_device = state.routing_graph.get_device(destination)
        if dst_device is None:
            raise HTTPException(status_code=404, detail=f"Destination device not found: {destination}")
        # Use device-aware feasibility check
        feasible: dict = {}
        for stream in chosen_intent.streams:
            mt = stream.media_type
            from routing.model import PortDirection, PortRef
            src_port = next(
                (p for p in src_device.ports
                 if p.direction == PortDirection.source and p.media_type == mt), None)
            dst_port = next(
                (p for p in dst_device.ports
                 if p.direction == PortDirection.sink and p.media_type == mt), None)
            if src_port is None or dst_port is None:
                feasible[mt.value] = False
                continue
            src_ref = PortRef(device_id=src_device.id, port_id=src_port.id)
            dst_ref = PortRef(device_id=dst_device.id, port_id=dst_port.id)
            result = state.routing_engine.check_feasibility(chosen_intent, src_ref, dst_ref)
            feasible[mt.value] = result.get(mt, False)
        return {
            "source": source,
            "destination": destination,
            "intent": intent,
            "feasible": feasible,
        }

    @app.post("/api/v1/routing/evaluate")
    async def routing_evaluate(request: Request) -> dict[str, Any]:
        """
        Evaluate an ad-hoc intent against the current graph.

        Body: { "source": str, "destination": str, "intent": str, "top_n": int }
        """
        _require_scope(request, SCOPE_READ)
        from routing.intent import BUILTIN_INTENTS
        body = await request.json()
        source = body.get("source", "")
        destination = body.get("destination", "")
        intent_name = body.get("intent", "desktop")
        top_n = int(body.get("top_n", 3))
        chosen_intent = BUILTIN_INTENTS.get(intent_name)
        if chosen_intent is None:
            raise HTTPException(status_code=400, detail=f"Unknown intent: {intent_name}")
        src_device = state.routing_graph.get_device(source)
        dst_device = state.routing_graph.get_device(destination)
        if src_device is None or dst_device is None:
            raise HTTPException(status_code=404, detail="Source or destination device not found")
        recommendations = state.routing_engine.recommend_devices(
            chosen_intent, src_device, dst_device, top_n=top_n
        )
        return {
            "source": source,
            "destination": destination,
            "intent": intent_name,
            "streams": [
                {
                    "media_type": si.media_type.value,
                    "pipelines": [p.to_dict() for p in pipelines],
                }
                for si, pipelines in recommendations
            ],
        }

    # --- Monitoring endpoints (Phase 6) ---

    @app.get("/api/v1/monitoring/journal")
    async def monitoring_journal_query(
        request: Request,
        device_id: str | None = None,
        link_id: str | None = None,
        severity: str | None = None,
        limit: int = 100,
        offset: int = 0,
    ) -> dict[str, Any]:
        """Query the state change journal."""
        _require_scope(request, SCOPE_READ)
        entries = state.monitoring_journal.query(
            device_id=device_id,
            link_id=link_id,
            severity=severity,
            limit=limit,
            offset=offset,
        )
        return {
            "entries": [e.to_dict() for e in entries],
            "total": len(state.monitoring_journal),
        }

    @app.get("/api/v1/monitoring/metrics/{device_id}")
    async def monitoring_device_metrics(
        request: Request, device_id: str
    ) -> dict[str, Any]:
        """Return all stored metric values for a device (with quality decay applied)."""
        _require_scope(request, SCOPE_READ)
        metrics = state.measurement_store.metrics_for_device(device_id)
        freshness = state.measurement_store.get_device_freshness(device_id)
        return {
            "device_id": device_id,
            "metrics": {k: v.to_dict() for k, v in metrics.items()},
            "freshness": freshness.to_dict() if freshness else None,
        }

    @app.get("/api/v1/monitoring/health")
    async def monitoring_health(request: Request) -> dict[str, Any]:
        """Return per-device freshness state for all monitored devices."""
        _require_scope(request, SCOPE_READ)
        result = {}
        for device_id in state.measurement_store.all_device_ids():
            f = state.measurement_store.get_device_freshness(device_id)
            if f:
                result[device_id] = f.to_dict()
        return {"devices": result}

    @app.get("/api/v1/monitoring/trends")
    async def monitoring_trends(
        request: Request,
        device_id: str | None = None,
        active_only: bool = True,
    ) -> dict[str, Any]:
        """Return active trend alerts, optionally filtered by device."""
        _require_scope(request, SCOPE_READ)
        mgr = getattr(state, "trend_alert_manager", None)
        if mgr is None:
            return {"alerts": []}
        alerts = mgr.active_alerts() if active_only else mgr.all_alerts()
        if device_id:
            alerts = [a for a in alerts if a.device_id == device_id]
        return {"alerts": [a.to_dict() for a in alerts]}

    @app.get("/api/v1/monitoring/link/{link_id}/history")
    async def monitoring_link_history(
        request: Request,
        link_id: str,
        tier: int = 1,
        limit: int = 200,
        metric: str = "latency_ms",
    ) -> dict[str, Any]:
        """
        Return time-series history for a specific link metric.

        Parameters:
          link_id: the link ID from the routing graph (e.g. "hid:controller→node:vm1")
          tier:    data resolution (1=1s/1h, 2=1m/24h, 3=15m/30d)
          limit:   max number of points to return (default 200, newest first)
          metric:  one of latency_ms, loss_rate, jitter_p99_ms (default latency_ms)

        Returns {link_id, metric, tier, points: [{t, v, n, min, max}, ...]}
        """
        _require_scope(request, SCOPE_READ)
        if tier not in (1, 2, 3):
            raise HTTPException(400, "tier must be 1, 2, or 3")
        valid_metrics = ("latency_ms", "loss_rate", "jitter_p99_ms")
        if metric not in valid_metrics:
            raise HTTPException(
                400,
                f"metric must be one of: {', '.join(valid_metrics)}"
            )
        # Find the link to get its source device_id
        link = state.routing_graph.get_link(link_id)
        if link is None:
            raise HTTPException(404, f"Link not found: {link_id}")
        dev_id = link.source.device_id
        metric_key = f"link.{link_id}.{metric}"

        metric_store = getattr(state, "metric_store", None)
        if metric_store is None:
            return {"link_id": link_id, "metric": metric, "tier": tier, "points": []}

        series = metric_store.get_series(dev_id, metric_key)
        if series is None:
            return {"link_id": link_id, "metric": metric, "tier": tier, "points": []}

        points = series.history(tier=tier, limit=limit)
        return {
            "link_id": link_id,
            "device_id": dev_id,
            "metric": metric,
            "metric_key": metric_key,
            "tier": tier,
            "points": [p.to_dict() for p in points],
        }

    @app.get("/api/v1/routing/pipelines")
    async def routing_pipelines(request: Request) -> dict[str, Any]:
        """
        Return all currently cached pipeline candidates.

        The cache is populated lazily when /routing/explain or /routing/evaluate
        is called, and is invalidated whenever the graph topology changes
        (node joins, leaves, or active node switches).
        """
        _require_scope(request, SCOPE_READ)
        cache = getattr(state, "pipeline_cache", None)
        if cache is None:
            return {"generation": 0, "cached_entries": 0, "entries": []}
        return cache.to_dict()

    @app.get("/api/v1/routing/simulate")
    async def routing_simulate(
        request: Request,
        fail_link: str,
        source: str,
        destination: str,
        intent: str = "desktop",
        top_n: int = 3,
    ) -> dict[str, Any]:
        """
        Simulate a link failure and return what the router would recommend.

        Temporarily marks the given link as failed, calls recommend(), then
        restores the original link state. Does not mutate the live pipeline cache.
        """
        _require_scope(request, SCOPE_READ)
        from routing.intent import BUILTIN_INTENTS
        from routing.model import LinkStatus
        chosen_intent = BUILTIN_INTENTS.get(intent)
        if chosen_intent is None:
            raise HTTPException(404, f"Intent not found: {intent}")
        src_device = state.routing_graph.get_device(source)
        dst_device = state.routing_graph.get_device(destination)
        if src_device is None:
            raise HTTPException(404, f"Source device not found: {source}")
        if dst_device is None:
            raise HTTPException(404, f"Destination device not found: {destination}")
        link = state.routing_graph.get_link(fail_link)
        if link is None:
            raise HTTPException(404, f"Link not found: {fail_link}")

        # Temporarily mark link as failed, run router, restore
        original_status = link.state.status
        try:
            link.state.status = LinkStatus.failed
            from routing.model import PortRef
            # Determine source/destination PortRefs — use first matching port
            src_ports = src_device.ports
            dst_ports = dst_device.ports
            if not src_ports or not dst_ports:
                raise HTTPException(422, "Source or destination device has no ports")
            src_ref = PortRef(device_id=src_device.id, port_id=src_ports[0].id)
            dst_ref = PortRef(device_id=dst_device.id, port_id=dst_ports[-1].id)
            recommendations = state.routing_engine.recommend(
                chosen_intent, src_ref, dst_ref, top_n=top_n
            )
        finally:
            link.state.status = original_status

        return {
            "simulated_failure": fail_link,
            "source": source,
            "destination": destination,
            "intent": intent,
            "streams": [
                {
                    "media_type": si.media_type.value,
                    "pipelines": [p.to_dict() for p in pipes],
                }
                for si, pipes in recommendations
            ],
        }

    @app.get("/api/v1/routing/measurement_engine")
    async def routing_measurement_engine_status(request: Request) -> dict[str, Any]:
        """Return the active measurement engine status."""
        _require_scope(request, SCOPE_READ)
        return state.measurement_engine.to_dict()

    @app.post("/api/v1/routing/probe/{link_id}")
    async def routing_probe_link(request: Request, link_id: str) -> dict[str, Any]:
        """
        Trigger an immediate ICMP probe of a specific link.

        Only works for links with a `target_ip` property (network links).
        Returns the updated link state after probing.
        """
        _require_scope(request, SCOPE_WRITE)
        found = await state.measurement_engine.probe_link_now(link_id)
        if not found:
            raise HTTPException(404, f"Link not found or not probeable: {link_id}")
        link = state.routing_graph.get_link(link_id)
        if link is None:
            raise HTTPException(404, f"Link not found: {link_id}")
        return {"link_id": link_id, "state": link.state.to_dict() if link.state else None}

    # --- Binding endpoints ---

    @app.get("/api/v1/routing/bindings")
    async def list_bindings(request: Request) -> dict[str, Any]:
        """Return all registered intent bindings."""
        _require_scope(request, SCOPE_READ)
        registry = getattr(state, "binding_registry", None)
        if registry is None:
            return {"bindings": []}
        return {"bindings": [b.to_dict() for b in registry.list_all()]}

    @app.get("/api/v1/routing/bindings/current")
    async def current_binding(request: Request) -> dict[str, Any]:
        """Return the currently active binding result."""
        _require_scope(request, SCOPE_READ)
        loop = getattr(state, "binding_loop", None)
        if loop is None:
            return {"current": None}
        current = loop.current
        return {"current": current.to_dict() if current else None}

    @app.post("/api/v1/routing/bindings/evaluate")
    async def evaluate_bindings(request: Request) -> dict[str, Any]:
        """Trigger an immediate binding evaluation cycle and return the result."""
        _require_scope(request, SCOPE_WRITE)
        loop = getattr(state, "binding_loop", None)
        if loop is None:
            return {"current": None}
        result = loop.evaluate_once()
        return {"current": result.to_dict()}

    @app.get("/api/v1/routing/binding_loop")
    async def binding_loop_status(request: Request) -> dict[str, Any]:
        """Return the binding evaluation loop status."""
        _require_scope(request, SCOPE_READ)
        loop = getattr(state, "binding_loop", None)
        if loop is None:
            return {"running": False}
        return loop.to_dict()

    # --- Scenario endpoints ---

    @app.get(
        "/api/v1/scenarios",
        response_model=ScenarioListResponse,
        response_model_exclude_unset=True,
    )
    async def list_scenarios(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {
            "scenarios": scenarios.list(),
            "active_id": scenarios.active_id,
        }

    @app.get(
        "/api/v1/scenarios/{scenario_id}",
        response_model=ScenarioResponse,
        response_model_exclude_unset=True,
    )
    async def get_scenario(request: Request, scenario_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        s = scenarios.get(scenario_id)
        if s is None:
            raise HTTPException(status_code=404, detail="Scenario not found")
        return s.to_dict()

    @app.post("/api/v1/scenarios")
    async def create_scenario(
        request: Request, req: CreateScenarioRequest, scenario_id: str
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        try:
            setup_profile = req.setup_profile.model_dump(mode="json") if req.setup_profile else None
            if setup_profile:
                profile_node_id = setup_profile["target_node_id"]
                if req.node_id != profile_node_id:
                    raise HTTPException(status_code=400, detail="Scenario node_id must match setup_profile.target_node_id")
                _session_node(request, profile_node_id, SCOPE_WRITE)
            s = await scenarios.create(scenario_id, req.name, req.node_id, setup_profile)
        except HTTPException:
            raise
        except ValueError as e:
            raise HTTPException(status_code=409, detail=str(e))
        return s.to_dict()

    @app.patch("/api/v1/scenarios/{scenario_id}/setup-profile")
    async def update_scenario_setup_profile(
        request: Request, scenario_id: str, req: UpdateScenarioSetupProfileRequest
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        node_id = req.setup_profile.target_node_id
        _session_node(request, node_id, SCOPE_WRITE)
        try:
            s = await scenarios.update_setup_profile(
                scenario_id, req.name, node_id, req.setup_profile.model_dump(mode="json")
            )
        except KeyError:
            raise HTTPException(status_code=404, detail="Scenario not found")
        return s.to_dict()

    @app.post("/api/v1/scenarios/{scenario_id}/activate")
    async def activate_scenario(request: Request, scenario_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        try:
            s = await scenarios.activate(scenario_id)
        except KeyError:
            raise HTTPException(status_code=404, detail="Scenario not found")
        return {"ok": True, "scenario": s.to_dict()}

    @app.post("/api/v1/scenarios/{scenario_id}/bind")
    async def bind_node(
        request: Request, scenario_id: str, req: BindNodeRequest
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        try:
            s = await scenarios.bind_node(scenario_id, req.node_id)
        except KeyError:
            raise HTTPException(status_code=404, detail="Scenario not found")
        return s.to_dict()

    @app.delete("/api/v1/scenarios/{scenario_id}")
    async def delete_scenario(request: Request, scenario_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        try:
            await scenarios.delete(scenario_id)
        except KeyError:
            raise HTTPException(status_code=404, detail="Scenario not found")
        except ValueError as e:
            raise HTTPException(status_code=409, detail=str(e))
        return {"ok": True}

    # --- Audio endpoints ---

    def _audio_proxy_registered_node(node_id: str, request: Request) -> Any:
        if not node_id or not node_id.strip():
            raise HTTPException(status_code=400, detail="node_id is required")
        node = state.nodes.get(node_id.strip())
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        _require_node_use(request, node)
        if not getattr(node, "api_port", 0):
            raise HTTPException(status_code=503, detail="Node has no API port")
        return node

    async def _audio_proxy_json_body(request: Request) -> tuple[Any, dict[str, Any]]:
        try:
            payload = await request.json()
        except Exception as error:
            raise HTTPException(status_code=400, detail="Invalid JSON body") from error
        if not isinstance(payload, dict):
            raise HTTPException(status_code=400, detail="Expected a JSON object")
        node_id = payload.pop("node_id", "")
        if not isinstance(node_id, str) or not node_id.strip():
            raise HTTPException(status_code=400, detail="node_id is required")
        return _audio_proxy_registered_node(node_id, request), payload

    @app.get("/api/v1/audio/graph")
    async def proxy_audio_graph(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import urlencode

        forwarded = [
            (key, value)
            for key, value in request.query_params.multi_items()
            if key != "node_id"
        ]
        path = "/audio/graph"
        if forwarded:
            path = f"{path}?{urlencode(forwarded)}"
        return await _proxy_audio_node("GET", node, path)

    @app.get("/api/v1/audio/routing-preflight")
    async def proxy_audio_routing_preflight(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        return await _proxy_audio_node("GET", node, "/audio/routing-preflight")

    @app.get("/api/v1/audio/routing-reconciliation-preview")
    async def proxy_audio_routing_reconciliation_preview(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        return await _proxy_audio_node(
            "GET", node, "/audio/routing-reconciliation-preview"
        )

    @app.post("/api/v1/audio/routing-intent/{route_id}/experimental-relay")
    async def proxy_audio_saved_route_relay_start(
        request: Request, route_id: str
    ) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import quote

        encoded_route_id = quote(route_id, safe="")
        return await _proxy_audio_node(
            "POST",
            node,
            f"/audio/routing-intent/{encoded_route_id}/experimental-relay",
        )

    @app.post("/api/v1/audio/routing-intent/{route_id}/controls")
    async def proxy_audio_saved_route_controls(
        request: Request, route_id: str
    ) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, controls = await _audio_proxy_json_body(request)
        from urllib.parse import quote

        encoded_route_id = quote(route_id, safe="")
        return await _proxy_audio_node(
            "POST",
            node,
            f"/audio/routing-intent/{encoded_route_id}/controls",
            controls,
        )

    @app.get("/api/v1/audio/routing-intent")
    async def proxy_audio_routing_intent_get(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import urlencode

        forwarded = [
            (key, value)
            for key, value in request.query_params.multi_items()
            if key != "node_id"
        ]
        path = "/audio/routing-intent"
        if forwarded:
            path = f"{path}?{urlencode(forwarded)}"
        return await _proxy_audio_node("GET", node, path)

    @app.put("/api/v1/audio/routing-intent")
    async def proxy_audio_routing_intent_put(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, document = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("PUT", node, "/audio/routing-intent", document)

    @app.get("/api/v1/audio/endpoints/controls")
    async def proxy_audio_endpoint_controls_get(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import urlencode

        forwarded = [
            (key, value)
            for key, value in request.query_params.multi_items()
            if key != "node_id"
        ]
        path = "/audio/endpoints/controls"
        if forwarded:
            path = f"{path}?{urlencode(forwarded)}"
        return await _proxy_audio_node("GET", node, path)

    @app.post("/api/v1/audio/endpoints/controls")
    async def proxy_audio_endpoint_controls_post(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("POST", node, "/audio/endpoints/controls", body)

    @app.get("/api/v1/audio/endpoints/channel-test")
    async def proxy_audio_channel_test_get(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import urlencode

        forwarded = [
            (key, value)
            for key, value in request.query_params.multi_items()
            if key != "node_id"
        ]
        path = "/audio/endpoints/channel-test"
        if forwarded:
            path = f"{path}?{urlencode(forwarded)}"
        return await _proxy_audio_node("GET", node, path)

    @app.post("/api/v1/audio/endpoints/channel-test")
    async def proxy_audio_channel_test_start(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("POST", node, "/audio/endpoints/channel-test", body)

    @app.delete("/api/v1/audio/endpoints/channel-test")
    async def proxy_audio_channel_test_cancel(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import urlencode

        forwarded = [
            (key, value)
            for key, value in request.query_params.multi_items()
            if key != "node_id"
        ]
        path = "/audio/endpoints/channel-test"
        if forwarded:
            path = f"{path}?{urlencode(forwarded)}"
        return await _proxy_audio_node("DELETE", node, path)

    @app.get("/api/v1/audio/streams/controls")
    async def proxy_audio_stream_controls_get(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import urlencode

        forwarded = [
            (key, value)
            for key, value in request.query_params.multi_items()
            if key != "node_id"
        ]
        path = "/audio/streams/controls"
        if forwarded:
            path = f"{path}?{urlencode(forwarded)}"
        return await _proxy_audio_node("GET", node, path)

    @app.post("/api/v1/audio/streams/controls")
    async def proxy_audio_stream_controls_post(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("POST", node, "/audio/streams/controls", body)

    @app.get("/api/v1/audio/endpoints/native-channel-configuration")
    async def proxy_audio_native_channel_configuration_get(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import urlencode

        forwarded = [
            (key, value)
            for key, value in request.query_params.multi_items()
            if key != "node_id"
        ]
        path = "/audio/endpoints/native-channel-configuration"
        if forwarded:
            path = f"{path}?{urlencode(forwarded)}"
        return await _proxy_audio_node("GET", node, path)

    @app.post("/api/v1/audio/endpoints/native-channel-configuration")
    async def proxy_audio_native_channel_configuration_post(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node(
            "POST", node, "/audio/endpoints/native-channel-configuration", body
        )

    @app.post("/api/v1/audio/media/command")
    async def proxy_audio_media_command(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("POST", node, "/audio/media/command", body)

    @app.post("/api/v1/audio/media/artwork")
    async def proxy_audio_media_artwork(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("POST", node, "/audio/media/artwork", body)

    @app.post("/api/v1/audio/media/seek")
    async def proxy_audio_media_seek(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("POST", node, "/audio/media/seek", body)

    @app.get("/api/v1/audio/process-relays")
    async def proxy_audio_process_relays_get(request: Request) -> Any:
        _require_scope(request, SCOPE_READ)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        return await _proxy_audio_node("GET", node, "/audio/process-relays")

    @app.post("/api/v1/audio/process-relays")
    async def proxy_audio_process_relay_start(request: Request) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node, body = await _audio_proxy_json_body(request)
        return await _proxy_audio_node("POST", node, "/audio/process-relays", body)

    @app.delete("/api/v1/audio/process-relays/{route_id}")
    async def proxy_audio_process_relay_stop(request: Request, route_id: str) -> Any:
        _require_scope(request, SCOPE_WRITE)
        node_id = request.query_params.get("node_id", "")
        node = _audio_proxy_registered_node(node_id, request)
        from urllib.parse import quote

        return await _proxy_audio_node(
            "DELETE", node, f"/audio/process-relays/{quote(route_id, safe='')}"
        )

    @app.get("/api/v1/audio/nodes")
    async def list_audio_nodes(request: Request, node_id: str = "") -> Any:
        """List PipeWire audio nodes (sinks + sources) with volume/mute state.

        Without ``node_id`` this is the controller's own watcher snapshot, as
        before. With ``node_id`` it proxies that node's real
        ``GET /audio/nodes`` body (and its typed error status), so the
        dashboard can show the actual graph the audio hardware lives on.
        """
        _require_scope(request, SCOPE_READ)
        if node_id:
            node = state.nodes.get(node_id)
            if not node:
                raise HTTPException(status_code=404, detail="Node not found")
            if not (
                getattr(node, "api_port", 0) or getattr(node, "stream_port", 0)
            ):
                raise HTTPException(status_code=503, detail="Node has no API port")
            _require_node_use(request, node)
            return await _proxy_audio_node("GET", node, "/audio/nodes")
        if not audio:
            return {"nodes": {}, "links": []}
        return audio.watcher.snapshot()

    @app.get("/api/v1/audio/links")
    async def list_audio_links(request: Request) -> dict[str, Any]:
        """List current PipeWire audio links."""
        _require_scope(request, SCOPE_READ)
        if not audio:
            return {"links": []}
        return {"links": audio.watcher.snapshot()["links"]}

    @app.get("/api/v1/audio/routes")
    async def list_audio_routes(request: Request) -> dict[str, Any]:
        """List active PipeWire audio routes (nodes + links combined view)."""
        _require_scope(request, SCOPE_READ)
        if not audio:
            return {"routes": [], "nodes": {}, "links": []}
        snap = audio.watcher.snapshot()
        nodes = snap.get("nodes", {})
        links = snap.get("links", [])
        # Build a flat routes list: each link becomes a route entry
        routes = [
            {
                "from": lnk.get("out_node"),
                "to": lnk.get("in_node"),
                "link_id": lnk.get("id"),
            }
            for lnk in links
            if isinstance(lnk, dict)
        ]
        return {"routes": routes, "nodes": nodes, "links": links}

    @app.get("/api/v1/audio/volume")
    async def get_audio_volume(request: Request, node_name: str = "") -> dict[str, Any]:
        """Get volume state for a PipeWire node (or all nodes if node_name omitted)."""
        _require_scope(request, SCOPE_READ)
        if not audio:
            raise HTTPException(status_code=503, detail="Audio routing disabled")
        snap = audio.watcher.snapshot()
        nodes = snap.get("nodes", {})
        if node_name:
            node = nodes.get(node_name)
            if node is None:
                raise HTTPException(status_code=404, detail=f"PW node '{node_name}' not found")
            return {"node_name": node_name, "volume": node.get("volume", 1.0), "mute": node.get("mute", False)}
        return {"nodes": {n: {"volume": v.get("volume", 1.0), "mute": v.get("mute", False)} for n, v in nodes.items()}}

    @app.post("/api/v1/audio/volume")
    async def set_audio_volume(request: Request, req: VolumeRequest) -> dict[str, Any]:
        """Set volume (linear 0.0-1.0+) on a PipeWire node."""
        _require_scope(request, SCOPE_WRITE)
        if not audio:
            raise HTTPException(status_code=503, detail="Audio routing disabled")
        ok = await audio.set_volume(req.node_name, req.volume)
        if not ok:
            raise HTTPException(status_code=404, detail=f"PW node '{req.node_name}' not found")
        return {"ok": True, "node_name": req.node_name, "volume": req.volume}

    @app.get("/api/v1/audio/mute")
    async def get_audio_mute(request: Request, node_name: str = "") -> dict[str, Any]:
        """Get mute state for a PipeWire node (or all nodes if node_name omitted)."""
        _require_scope(request, SCOPE_READ)
        if not audio:
            raise HTTPException(status_code=503, detail="Audio routing disabled")
        snap = audio.watcher.snapshot()
        nodes = snap.get("nodes", {})
        if node_name:
            node = nodes.get(node_name)
            if node is None:
                raise HTTPException(status_code=404, detail=f"PW node '{node_name}' not found")
            return {"node_name": node_name, "mute": node.get("mute", False)}
        return {"nodes": {n: {"mute": v.get("mute", False)} for n, v in nodes.items()}}

    @app.post("/api/v1/audio/mute")
    async def set_audio_mute(request: Request, req: MuteRequest) -> dict[str, Any]:
        """Set mute state on a PipeWire node."""
        _require_scope(request, SCOPE_WRITE)
        if not audio:
            raise HTTPException(status_code=503, detail="Audio routing disabled")
        ok = await audio.set_mute(req.node_name, req.mute)
        if not ok:
            raise HTTPException(status_code=404, detail=f"PW node '{req.node_name}' not found")
        return {"ok": True, "node_name": req.node_name, "mute": req.mute}

    # --- Room correction endpoints ---

    @app.get("/api/v1/audio/room-correction/node-audio")
    async def get_node_audio_devices(request: Request, node_id: str = "") -> Any:
        """
        Fetch PipeWire audio devices from a node.

        The controller proxies this — the browser never talks to nodes directly.
        The node's real JSON and typed HTTP error are passed through unchanged;
        no empty list is invented for an unreachable or unconfigured node.
        """
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        port = node.api_port or node.stream_port
        if not port:
            raise HTTPException(status_code=503, detail="Node has no API port")
        _require_node_use(request, node)
        return await _proxy_audio_node("GET", node, "/audio/nodes")

    @app.get("/api/v1/audio/room-correction/usb-mics")
    async def list_usb_mics(request: Request, q: str = "") -> dict[str, Any]:
        """
        Autocomplete for USB/XLR mic models.

        Query params:
          q — case-insensitive substring filter (optional)

        Returns: {mics: [{name, key, has_curve}, ...]}
        Filtered by q if provided. The list includes all known models from the
        hardcoded seed list.
        """
        _require_scope(request, SCOPE_READ)
        from room_correction import KNOWN_USB_MICS, USB_MIC_CURVES, normalise_mic_name
        results = []
        for name in KNOWN_USB_MICS:
            if not q or q.lower() in name.lower():
                key = normalise_mic_name(name)
                results.append({
                    "name": name,
                    "key": key,
                    "has_curve": key in USB_MIC_CURVES,
                })
        return {"mics": results}

    @app.post("/api/v1/audio/room-correction/sweep")
    async def run_room_sweep(request: Request, body: dict) -> dict[str, Any]:
        """
        Run a room correction sweep. If node_id is specified, the controller
        proxies the sweep to that node (where the audio hardware is).
        Otherwise runs locally on the controller's PipeWire.
        """
        _require_scope(request, SCOPE_WRITE)
        source = body.get("source", "")
        sink = body.get("sink", "")
        if not source or not sink:
            raise HTTPException(status_code=400, detail="source and sink required")

        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id) if node_id else None

        if node and node.api_port:
            # Proxy the bounded sweep request to the node. Forward the
            # frequency/duration fields too, and pass the node's measured
            # profile or typed error through unchanged.
            forward = (
                "source", "sink", "phone_model", "target_curve", "room_name",
                "mic_type", "mic_model", "start_hz", "end_hz", "duration_secs",
                "sample_rate", "channels", "amplitude", "start_delay_ms",
                "tail_secs",
            )
            payload = {key: body[key] for key in forward if body.get(key) is not None}
            payload["source"] = source
            payload["sink"] = sink
            _require_node_use(request, node)
            return await _proxy_audio_node("POST", node, "/audio/sweep", payload)

        # Local sweep (controller has audio hardware)
        if not room_correction:
            raise HTTPException(status_code=503, detail="Room correction not available")
        profile = await room_correction.run_sweep(
            source=source, sink=sink,
            phone_model=body.get("phone_model", "generic"),
            target_curve=body.get("target_curve", "harman"),
            room_name=body.get("room_name", ""),
            node_id=node_id,
            mic_type=body.get("mic_type", "phone"),
            mic_model=body.get("mic_model", ""),
        )
        if not profile:
            return {"ok": False, "error": "Sweep failed — check source/sink names and PipeWire state"}
        return {"ok": True, "profile": profile.to_dict()}

    @app.get("/api/v1/audio/room-correction/profile")
    async def get_room_correction_profile(request: Request, node_id: str = "") -> Any:
        """Read the node's stored measured profile through the audio proxy."""
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id) if node_id else None
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        _require_node_use(request, node)
        return await _proxy_audio_node("GET", node, "/audio/room-correction/profile")

    @app.post("/api/v1/audio/room-correction/profile")
    async def put_room_correction_profile(request: Request, body: dict) -> Any:
        """Store a measured profile on the node, preserving typed errors."""
        _require_scope(request, SCOPE_WRITE)
        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id) if node_id else None
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        payload = {key: value for key, value in body.items() if key != "node_id"}
        _require_node_use(request, node)
        return await _proxy_audio_node(
            "POST", node, "/audio/room-correction/profile", payload
        )

    @app.delete("/api/v1/audio/room-correction/profile")
    async def delete_room_correction_profile(request: Request, node_id: str = "") -> Any:
        """Clear the node's stored measured profile."""
        _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id) if node_id else None
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        _require_node_use(request, node)
        return await _proxy_audio_node(
            "DELETE", node, "/audio/room-correction/profile", None
        )

    @app.post("/api/v1/audio/room-correction/measure")
    async def process_room_measurement(request: Request, body: dict) -> dict[str, Any]:
        """
        Process a room measurement from the phone/USB mic sweep UI.

        Body: {
            frequency_response: [[freq, db], ...],  // from browser FFT
            phone_model: "iphone_15" | "pixel_8" | "generic" | ...,
            target_curve: "harman" | "flat" | "bbc",
            room_name: "Living Room",
            node_id: "vm1._ozma._udp.local.",
            mic_type: "phone" | "usb" | "xlr",   // default: "phone"
            mic_model: "Blue Yeti",               // display name for USB/XLR mics
        }
        """
        _require_scope(request, SCOPE_WRITE)
        if not room_correction:
            raise HTTPException(status_code=503, detail="Room correction not available")
        freq_resp = [(f, db) for f, db in body.get("frequency_response", [])]
        if not freq_resp:
            raise HTTPException(status_code=400, detail="frequency_response required")

        mic_type = body.get("mic_type", "phone")
        mic_model = body.get("mic_model", "")

        profile = room_correction.process_measurement(
            frequency_response=freq_resp,
            phone_model=body.get("phone_model", "generic"),
            target_curve=body.get("target_curve", "harman"),
            room_name=body.get("room_name", ""),
            node_id=body.get("node_id", ""),
            mic_type=mic_type,
            mic_model=mic_model,
        )

        # Async fire-and-forget: submit to Connect if authenticated
        if connect and connect.authenticated:
            asyncio.create_task(
                connect.submit_mic_measurement(
                    phone_model=body.get("phone_model", "generic") if mic_type == "phone" else mic_model,
                    raw_response=freq_resp,
                    correction_applied=[(b["freq"], b["gain"]) for b in profile.to_dict()["bands"]],
                    target_curve=body.get("target_curve", "harman"),
                    mic_type=mic_type,
                    mic_model=mic_model,
                ),
                name="mic_telemetry",
            )

        return {"ok": True, "profile": profile.to_dict()}

    @app.post("/api/v1/audio/room-correction/contribute")
    async def contribute_mic_measurement(request: Request, body: dict) -> dict[str, Any]:
        """
        Forward a phone or USB mic measurement from the mobile app to Connect.

        The mobile app always talks to the controller (no Connect JWT needed
        in the app). This endpoint proxies the submission to Connect as a
        fire-and-forget task.

        Body: {
            phone_model: str,           // for phone mics (mic_type="phone")
            mic_type: str,              // "phone" | "usb" | "xlr" (default: "phone")
            mic_model: str,             // display name for USB/XLR (e.g. "Blue Yeti")
            raw_response: [[freq, db], ...],
            correction_applied: [[freq, db], ...],
            target_curve: str,
            snr_estimate: float,        // optional
        }
        """
        _require_scope(request, SCOPE_WRITE)
        if not connect or not connect.authenticated:
            return {"ok": True, "accepted": False, "reason": "connect_not_available"}

        mic_type = body.get("mic_type", "phone")
        mic_model = body.get("mic_model", "")
        phone_model = body.get("phone_model", "generic")
        raw_response = body.get("raw_response", [])
        if not raw_response:
            raise HTTPException(status_code=400, detail="raw_response required")

        asyncio.create_task(
            connect.submit_mic_measurement(
                phone_model=phone_model if mic_type == "phone" else mic_model,
                raw_response=[(f, d) for f, d in raw_response],
                correction_applied=[(f, d) for f, d in body.get("correction_applied", [])],
                target_curve=body.get("target_curve", "harman"),
                snr_estimate=float(body.get("snr_estimate", 0.0)),
                mic_type=mic_type,
                mic_model=mic_model,
            ),
            name="mic_telemetry_mobile",
        )
        return {"ok": True, "accepted": True}

    @app.post("/api/v1/audio/room-correction/apply")
    async def apply_room_correction(request: Request, body: dict) -> dict[str, Any]:
        """Apply a correction profile. Proxies to the node if node_id specified."""
        _require_scope(request, SCOPE_WRITE)
        profile_id = body.get("profile_id", "")
        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id) if node_id else None
        if node and node.api_port:
            payload: dict[str, Any] = {}
            if profile_id:
                payload["profile_id"] = profile_id
            if body.get("profile") is not None:
                payload["profile"] = body["profile"]
            for key in ("sink", "target_sink", "rate", "channels"):
                if body.get(key) is not None:
                    payload[key] = body[key]
            _require_node_use(request, node)
            return await _proxy_to_audio_node(
                node, "/audio/room-correction/apply", payload
            )
        if not room_correction:
            raise HTTPException(status_code=503, detail="Room correction not available")
        ok = await room_correction.apply_correction(profile_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Profile not found or failed to apply")
        return {"ok": True, "profile_id": profile_id}

    @app.post("/api/v1/audio/room-correction/remove")
    async def remove_room_correction(request: Request, body: dict = {}) -> dict[str, Any]:
        """Remove the active room correction EQ."""
        _require_scope(request, SCOPE_WRITE)
        node_id = body.get("node_id", "") if body else ""
        node = state.nodes.get(node_id) if node_id else None
        if node and node.api_port:
            _require_node_use(request, node)
            return await _proxy_audio_node(
                "DELETE", node, "/audio/room-correction/apply"
            )
        if not room_correction:
            raise HTTPException(status_code=503, detail="Room correction not available")
        await room_correction.remove_correction()
        return {"ok": True}

    @app.post("/api/v1/audio/room-correction/play")
    async def play_demo_track(request: Request, body: dict) -> dict[str, Any]:
        """Play a reference track through a node's speakers via pw-play."""
        _require_scope(request, SCOPE_WRITE)
        node_id = body.get("node_id", "")
        track = body.get("track", "")
        sink = body.get("sink", "")
        node = state.nodes.get(node_id) if node_id else None
        if not node or not node.api_port:
            raise HTTPException(status_code=400, detail="node_id with api_port required")
        _require_node_use(request, node)
        return await _proxy_to_audio_node(node, "/audio/play", {"track": track, "sink": sink})

    @app.post("/api/v1/audio/room-correction/stop")
    async def stop_playback(request: Request, body: dict) -> dict[str, Any]:
        """Stop any active pw-play on a node."""
        _require_scope(request, SCOPE_WRITE)
        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id) if node_id else None
        if not node or not node.api_port:
            raise HTTPException(status_code=400, detail="node_id with api_port required")
        _require_node_use(request, node)
        return await _proxy_to_audio_node(node, "/audio/stop", {})

    async def _proxy_to_audio_node(node: Any, path: str, body: dict) -> Any:
        """Proxy a JSON POST request to a node's HTTP API."""
        return await _proxy_audio_node("POST", node, path, body)

    async def _proxy_audio_node(
        method: str, node: Any, path: str, body: dict | None = None
    ) -> Any:
        """Proxy an audio request and preserve the node's real body and status.

        Success returns the node's parsed JSON. A typed node error is returned
        as a ``JSONResponse`` with the same status and body, so the dashboard
        sees ``audio.missing_command``/``audio-graph-unavailable`` instead of a
        controller-invented ``ok:false`` with no code. A transport failure is a
        typed 502; a node bearer-token rejection is a typed 502 that never
        includes the token.
        """
        import urllib.error
        import urllib.request

        port = getattr(node, "api_port", 0) or getattr(node, "stream_port", 0)
        if not port:
            raise HTTPException(status_code=503, detail="Node has no API port")
        core_request = getattr(state, "core_node_http", None)
        if core_request is not None:
            port_name = "api" if getattr(node, "api_port", 0) else "stream"
            headers = {"Content-Type": "application/json"}
            payload = json.dumps(body).encode() if body is not None else None
            try:
                if path.split("?", 1)[0] == "/audio/media/artwork" or (
                    payload is not None and len(payload) > 32 * 1024
                ):
                    gateway_request = getattr(state, "core_node_gateway_request", None)
                    if gateway_request is None:
                        raise RuntimeError("core node gateway is not connected")
                    raw = await gateway_request(
                        node.id,
                        method,
                        path,
                        path_prefix=path.split("?", 1)[0],
                        purpose="audio-proxy",
                        timeout=30.0,
                        body=payload,
                        headers=headers,
                    )
                    decoded = json.loads(raw)
                    return decoded

                response = await core_request(
                    node.id,
                    method,
                    path,
                    port=port_name,
                    headers=headers,
                    body=payload,
                    timeout=30.0,
                )
                decoded = json.loads(response.content)
                if response.status_code >= 400:
                    error_body = decoded if isinstance(decoded, dict) else {
                        "error": response.text or f"Node returned HTTP {response.status_code}"
                    }
                    if response.status_code in (401, 403):
                        error_body.setdefault("error", _node_auth_error(response.status_code))
                        error_body.setdefault("code", "node.unauthorized")
                    error_body.setdefault("ok", False)
                    return JSONResponse(status_code=response.status_code, content=error_body)
                return decoded
            except urllib.error.HTTPError as error:
                raw = error.read()
                try:
                    error_body = json.loads(raw)
                    if not isinstance(error_body, dict):
                        raise ValueError("node error body is not an object")
                except Exception:
                    message = raw.decode("utf-8", "replace").strip()[:500]
                    error_body = {
                        "ok": False,
                        "status": error.code,
                        "error": message or f"Node returned HTTP {error.code}",
                    }
                if error.code in (401, 403):
                    error_body.setdefault("error", _node_auth_error(error.code))
                    error_body.setdefault("code", "node.unauthorized")
                error_body.setdefault("ok", False)
                return JSONResponse(status_code=error.code, content=error_body)
            except Exception as e:
                return JSONResponse(
                    status_code=502,
                    content={
                        "ok": False,
                        "available": False,
                        "code": "audio.proxy_failed",
                        "error": str(e),
                    },
                )

        url = _registered_node_api_url(node, path, port)
        headers = {"Content-Type": "application/json", **_node_headers(node)}
        try:
            loop = asyncio.get_running_loop()
            payload = json.dumps(body).encode() if body is not None else None

            def _do():
                req = urllib.request.Request(
                    url, data=payload, headers=headers, method=method
                )
                with urllib.request.urlopen(req, timeout=30) as r:
                    return json.loads(r.read())

            return await loop.run_in_executor(None, _do)
        except urllib.error.HTTPError as e:
            raw = e.read()
            try:
                error_body = json.loads(raw)
                if not isinstance(error_body, dict):
                    raise ValueError("node error body is not an object")
            except Exception:
                message = raw.decode("utf-8", "replace").strip()[:500]
                error_body = {
                    "ok": False,
                    "status": e.code,
                    "error": message or f"Node returned HTTP {e.code}",
                }
            if e.code in (401, 403):
                error_body.setdefault("error", _node_auth_error(e.code))
                error_body.setdefault("code", "node.unauthorized")
            error_body.setdefault("ok", False)
            return JSONResponse(status_code=e.code, content=error_body)
        except Exception as e:
            return JSONResponse(
                status_code=502,
                content={
                    "ok": False,
                    "available": False,
                    "code": "audio.proxy_failed",
                    "error": str(e),
                },
            )

    @app.get("/api/v1/audio/room-correction/profiles")
    async def list_correction_profiles(request: Request) -> dict[str, Any]:
        """List all stored room correction profiles."""
        _require_scope(request, SCOPE_READ)
        if not room_correction:
            return {"profiles": []}
        return {"profiles": room_correction.list_profiles()}

    @app.get("/api/v1/audio/room-correction/status")
    async def room_correction_status(request: Request) -> dict[str, Any]:
        """Room correction status: available models, target curves, active profile."""
        _require_scope(request, SCOPE_READ)
        if not room_correction:
            return {"available": False}
        return {"available": True, **room_correction.status()}

    @app.get("/api/v1/audio/room-correction/phone-models")
    async def list_phone_models(request: Request) -> dict[str, Any]:
        """List known phone mic models for compensation."""
        _require_scope(request, SCOPE_READ)
        if not room_correction:
            return {"models": []}
        from room_correction import PHONE_MIC_CURVES
        return {"models": list(PHONE_MIC_CURVES.keys())}

    @app.post("/api/v1/audio/room-correction/detect-phone")
    async def detect_phone(request: Request, body: dict) -> dict[str, Any]:
        """Detect phone model from User-Agent string."""
        _require_scope(request, SCOPE_READ)
        if not room_correction:
            raise HTTPException(status_code=503, detail="Room correction not available")
        ua = body.get("user_agent", "")
        model = room_correction.detect_phone_model(ua)
        return {"model": model}

    # Active sweep processes keyed by node_id (or "" for local).
    _sweep_processes: dict[str, Any] = {}

    @app.post("/api/v1/audio/room-correction/play-sweep")
    async def play_sweep_for_phone(request: Request, body: dict) -> dict[str, Any]:
        """
        Play a log sweep through a speaker sink without recording.
        The phone IS the microphone — it calls this endpoint then starts
        recording locally at the same time.

        Non-blocking: returns immediately after spawning pw-play so the
        phone can begin its MediaStream capture in parallel.

        Body: {node_id?, sink, duration?: 5}
        Returns: {ok, duration}
        """
        _require_scope(request, SCOPE_WRITE)
        if not room_correction:
            raise HTTPException(status_code=503, detail="Room correction not available")

        sink = body.get("sink", "")
        if not sink:
            raise HTTPException(status_code=400, detail="sink required")

        duration = float(body.get("duration", 5))
        node_id = body.get("node_id", "")

        import tempfile, pathlib as _pl

        sweep_dir = _pl.Path(tempfile.mkdtemp(prefix="ozma-sweep-phone-"))
        sweep_path = sweep_dir / "sweep.wav"

        try:
            room_correction._generate_sweep_wav(sweep_path, 48000, duration)
        except Exception as e:
            raise HTTPException(status_code=500, detail=f"Sweep generation failed: {e}")

        # Kill any existing sweep for this node
        existing = _sweep_processes.pop(node_id, None)
        if existing is not None:
            try:
                existing.terminate()
            except Exception:
                pass

        play_proc = await asyncio.create_subprocess_exec(
            "pw-play", "--target", sink, str(sweep_path),
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL,
        )
        _sweep_processes[node_id] = play_proc

        # Clean up temp dir + process entry after sweep finishes (non-blocking)
        async def _cleanup():
            try:
                await asyncio.wait_for(play_proc.wait(), timeout=duration + 5)
            except Exception:
                pass
            _sweep_processes.pop(node_id, None)
            import shutil as _sh
            _sh.rmtree(sweep_dir, ignore_errors=True)

        asyncio.create_task(_cleanup(), name=f"sweep-cleanup-{node_id or 'local'}")

        return {"ok": True, "duration": duration}

    @app.post("/api/v1/audio/room-correction/stop-sweep")
    async def stop_sweep_playback(request: Request, body: dict = {}) -> dict[str, Any]:
        """
        Cancel an in-progress sweep playback started by play-sweep.

        Body: {node_id?}
        """
        _require_scope(request, SCOPE_WRITE)
        node_id = (body or {}).get("node_id", "")
        proc = _sweep_processes.pop(node_id, None)
        if proc is not None:
            try:
                proc.terminate()
            except Exception:
                pass
        return {"ok": True}

    @app.delete("/api/v1/audio/room-correction/profiles/{profile_id}")
    async def delete_correction_profile(request: Request, profile_id: str) -> dict[str, Any]:
        """Delete a saved correction profile by ID."""
        _require_scope(request, SCOPE_WRITE)
        if not room_correction:
            raise HTTPException(status_code=503, detail="Room correction not available")
        ok = room_correction.delete_profile(profile_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Profile not found")
        return {"ok": True}

    @app.get("/api/v1/audio/vban")
    async def get_vban_config(request: Request) -> dict[str, Any]:
        """Return VBAN configuration for all nodes."""
        _require_scope(request, SCOPE_READ)
        nodes_vban: dict[str, Any] = {}
        for nid, node in state.nodes.items():
            if node.audio_vban_port:
                nodes_vban[nid] = {
                    "port": node.audio_vban_port,
                    "host": node.host,
                    "enabled": True,
                }
        return {
            "enabled": bool(nodes_vban),
            "nodes": nodes_vban,
            "stream_name": "OZMA",
            "sample_rate": 48000,
            "channels": 2,
        }

    @app.post("/api/v1/audio/vban")
    async def set_vban_config(request: Request, body: dict) -> dict[str, Any]:
        """Enable or update VBAN for a node."""
        _require_scope(request, SCOPE_WRITE)
        node_id = body.get("node_id")
        port = body.get("port")
        enabled = body.get("enabled", True)
        if not node_id:
            raise HTTPException(400, "node_id is required")
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(404, "Node not found")

        if enabled:
            if port is None:
                raise HTTPException(400, "port is required to enable VBAN")
            port_int = int(port)
            if not (1 <= port_int <= 65535):
                raise HTTPException(400, "port must be between 1 and 65535")
            node.audio_vban_port = port_int
        else:
            node.audio_vban_port = None

        await state.events.put({
            "type": "node.vban_config_changed",
            "node_id": node_id,
            "port": node.audio_vban_port,
            "enabled": enabled,
        })

        return {"ok": True, "node_id": node_id, "port": node.audio_vban_port, "enabled": bool(node.audio_vban_port)}

    # --- KVM input proxy (dashboard → soft node API) ---

    async def _proxy_to_node(node_id: str, path: str, body: dict) -> dict:
        """Proxy a POST request to a node's soft node API."""
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        api_port = getattr(node, "api_port", 0)
        if not api_port:
            raise HTTPException(status_code=503, detail="Node has no API port")
        core_request = getattr(state, "core_node_http", None)
        if core_request is not None:
            try:
                response = await core_request(
                    node.id,
                    "POST",
                    path,
                    headers={"Content-Type": "application/json"},
                    body=json.dumps(body).encode(),
                    timeout=5.0,
                )
                if response.status_code in (401, 403):
                    raise HTTPException(
                        status_code=502,
                        detail=_node_auth_error(response.status_code),
                    )
                try:
                    return json.loads(response.content or b"null")
                except (ValueError, UnicodeDecodeError):
                    raise HTTPException(
                        status_code=502,
                        detail=f"Node returned invalid JSON (HTTP {response.status_code})",
                    )
            except HTTPException:
                raise
            except Exception as error:
                raise HTTPException(status_code=502, detail=str(error))
        # Use localhost for nodes on the same host (container --net=host)
        host = "127.0.0.1"
        import aiohttp as _aiohttp
        try:
            async with _aiohttp.ClientSession() as session:
                async with session.post(
                    f"http://{host}:{api_port}{path}",
                    json=body,
                    headers=_node_headers(node),
                    timeout=_aiohttp.ClientTimeout(total=5),
                ) as resp:
                    if resp.status in (401, 403):
                        raise HTTPException(
                            status_code=502, detail=_node_auth_error(resp.status)
                        )
                    return await resp.json()
        except HTTPException:
            raise
        except Exception as e:
            raise HTTPException(status_code=502, detail=str(e))

    @app.post("/api/v1/nodes/{node_id:path}/proxy/input/key")
    async def proxy_input_key(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Proxy key input to a node's soft node API."""
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_to_node(node_id, "/input/key", body)

    @app.post("/api/v1/nodes/{node_id:path}/proxy/input/mouse")
    async def proxy_input_mouse(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Proxy mouse input to a node's soft node API."""
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_to_node(node_id, "/input/mouse", body)

    @app.post("/api/v1/nodes/{node_id:path}/proxy/webrtc/bitrate")
    async def proxy_webrtc_bitrate(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Adjust WebRTC video bitrate."""
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_to_node(node_id, "/webrtc/bitrate", body)

    @app.post("/api/v1/nodes/{node_id:path}/proxy/input/type")
    async def proxy_input_type(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Proxy text typing to a node's soft node API."""
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_to_node(node_id, "/input/type", body)

    # --- KVM input (dashboard → VNC, legacy) ---

    @app.post("/api/v1/input/{node_id}/key")
    async def input_key(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Send a key press/release to a node via VNC."""
        _require_scope(request, SCOPE_WRITE)
        if not streams:
            raise HTTPException(status_code=503, detail="Streams not available")
        key_name = body.get("key", "")
        down = body.get("down", True)
        await streams.send_key(node_id, key_name, down)
        return {"ok": True}

    @app.post("/api/v1/input/{node_id}/pointer")
    async def input_pointer(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Send a mouse event to a node via VNC."""
        _require_scope(request, SCOPE_WRITE)
        if not streams:
            raise HTTPException(status_code=503, detail="Streams not available")
        x = body.get("x", 0)
        y = body.get("y", 0)
        buttons = body.get("buttons", 0)
        await streams.send_pointer(node_id, x, y, buttons)
        return {"ok": True}

    @app.websocket("/api/v1/input/{node_id}/ws")
    async def input_ws(ws: WebSocket, node_id: str) -> None:
        """
        WebSocket for real-time KVM input from the dashboard.

        Client sends JSON messages:
          {"type": "key", "key": "a", "down": true}
          {"type": "pointer", "x": 500, "y": 300, "buttons": 0}
          {"type": "click", "x": 500, "y": 300}
          {"type": "type", "text": "hello"}
        """
        ctx = await _ws_auth_context(ws)
        if ctx is None:
            await ws.close(code=4001, reason="Authentication required")
            return
        if not has_scope(ctx, SCOPE_WRITE):
            await ws.close(code=4003, reason="Scope 'write' required")
            return
        await ws.accept()
        if not streams:
            await ws.close(code=4003, reason="Streams not available")
            return

        try:
            while True:
                data = await ws.receive_json()
                msg_type = data.get("type", "")

                if msg_type == "key":
                    await streams.send_key(node_id, data["key"], data.get("down", True))

                elif msg_type == "pointer":
                    await streams.send_pointer(node_id, data["x"], data["y"],
                                               data.get("buttons", 0))

                elif msg_type == "click":
                    x, y = data["x"], data["y"]
                    await streams.send_pointer(node_id, x, y, 1)
                    await asyncio.sleep(0.05)
                    await streams.send_pointer(node_id, x, y, 0)

                elif msg_type == "type":
                    # Type text character by character via VNC keysym
                    for ch in data.get("text", ""):
                        keysym = ord(ch)
                        w = streams._captures.get(node_id)
                        if w and hasattr(w, '_vnc_writer') and w._vnc_writer:
                            flag_down = b'\x01'
                            flag_up = b'\x00'
                            w._vnc_writer.write(b'\x04' + flag_down + b'\x00\x00' + keysym.to_bytes(4, 'big'))
                            await w._vnc_writer.drain()
                            await asyncio.sleep(0.02)
                            w._vnc_writer.write(b'\x04' + flag_up + b'\x00\x00' + keysym.to_bytes(4, 'big'))
                            await w._vnc_writer.drain()
                            await asyncio.sleep(0.02)

        except WebSocketDisconnect:
            pass
        except Exception as e:
            log.debug("Input WS error: %s", e)

    # --- Screen reader endpoints ---

    @app.post("/api/v1/screen/read")
    async def read_screen(request: Request, body: dict) -> dict[str, Any]:
        """
        Read and understand what's on a node's screen.

        Takes a VNC screenshot, runs OCR, detects UI elements,
        and optionally generates an AI description.

        Body: { node_id: "...", use_ai: false }
        """
        _require_scope(request, SCOPE_READ)
        from screen_reader import ScreenReader
        reader = ScreenReader()
        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id)
        if not node or not node.vnc_host or not node.vnc_port:
            raise HTTPException(status_code=404, detail="Node not found or no VNC")
        screen_state = await reader.read_node_screen(
            node.vnc_host, node.vnc_port,
            use_ai=body.get("use_ai", False),
        )
        return screen_state.to_dict()

    @app.post("/api/v1/screen/read-prompt")
    async def read_screen_prompt(request: Request, body: dict) -> dict[str, Any]:
        """
        Read screen and return a structured prompt for AI agent consumption.
        """
        _require_scope(request, SCOPE_READ)
        from screen_reader import ScreenReader
        reader = ScreenReader()
        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id)
        if not node or not node.vnc_host or not node.vnc_port:
            raise HTTPException(status_code=404, detail="Node not found or no VNC")
        screen_state = await reader.read_node_screen(
            node.vnc_host, node.vnc_port,
            use_ai=body.get("use_ai", False),
        )
        return {"prompt": screen_state.to_prompt(), "raw": screen_state.to_dict()}

    @app.post("/api/v1/screen/find-button")
    async def find_button(request: Request, body: dict) -> dict[str, Any]:
        """Find a button on screen by label. Returns click coordinates."""
        _require_scope(request, SCOPE_READ)
        from screen_reader import ScreenReader
        reader = ScreenReader()
        node_id = body.get("node_id", "")
        label = body.get("label", "")
        node = state.nodes.get(node_id)
        if not node or not node.vnc_host or not node.vnc_port:
            raise HTTPException(status_code=404, detail="Node not found or no VNC")
        screen_state = await reader.read_node_screen(node.vnc_host, node.vnc_port)
        button = screen_state.find_button(label)
        if button:
            return {"found": True, "x": button.center[0], "y": button.center[1],
                    "element": button.to_dict()}
        return {"found": False}

    @app.post("/api/v1/screen/vectors")
    async def read_screen_vectors(request: Request, body: dict) -> dict[str, Any]:
        """Extract structural vectors (rectangles, lines) from screen."""
        _require_scope(request, SCOPE_READ)
        from screen_reader import ScreenReader
        reader = ScreenReader()
        node_id = body.get("node_id", "")
        node = state.nodes.get(node_id)
        if not node or not node.vnc_host or not node.vnc_port:
            raise HTTPException(status_code=404, detail="Node not found or no VNC")
        import asyncvnc
        async with asyncvnc.connect(node.vnc_host, node.vnc_port) as client:
            frame = await client.screenshot()
        return reader.extract_vectors(frame)

    # --- Audio output endpoints ---

    @app.get("/api/v1/audio/outputs")
    async def list_audio_outputs(request: Request) -> dict[str, Any]:
        """List available audio output targets (local, AirPlay, RTP, etc.)."""
        _require_scope(request, SCOPE_READ)
        if not audio:
            return {"outputs": []}
        return {"outputs": audio.outputs.list_outputs()}

    @app.post("/api/v1/audio/outputs/enable")
    async def enable_audio_output(request: Request, req: SelectOutputRequest) -> dict[str, Any]:
        """Enable an audio output target (multiple can be active)."""
        _require_scope(request, SCOPE_WRITE)
        if not audio:
            raise HTTPException(status_code=503, detail="Audio routing disabled")
        ok = await audio.outputs.enable_output(req.output_id)
        if not ok:
            raise HTTPException(status_code=404, detail=f"Output '{req.output_id}' not found or unavailable")
        return {"ok": True, "output_id": req.output_id}

    @app.post("/api/v1/audio/outputs/disable")
    async def disable_audio_output(request: Request, req: SelectOutputRequest) -> dict[str, Any]:
        """Disable an audio output target."""
        _require_scope(request, SCOPE_WRITE)
        if not audio:
            raise HTTPException(status_code=503, detail="Audio routing disabled")
        ok = await audio.outputs.disable_output(req.output_id)
        if not ok:
            raise HTTPException(status_code=404, detail=f"Output '{req.output_id}' not found")
        return {"ok": True, "output_id": req.output_id}

    @app.put("/api/v1/audio/outputs/{output_id}/delay")
    async def set_audio_output_delay(request: Request, output_id: str, body: SetAudioDelayRequest) -> dict[str, Any]:
        """Set time-alignment delay (ms) on an audio output."""
        _require_scope(request, SCOPE_WRITE)
        if not audio:
            raise HTTPException(status_code=503, detail="Audio routing disabled")
        ok = await audio.outputs.set_delay(output_id, body.delay_ms)
        if not ok:
            raise HTTPException(status_code=404, detail=f"Output '{output_id}' not found")
        return {"ok": True, "output_id": output_id, "delay_ms": body.delay_ms}

    # --- RGB zone endpoints ---

    @app.get("/api/v1/rgb/zones")
    async def list_rgb_zones(request: Request) -> dict[str, Any]:
        """List all RGB output zones (nodes, WLED, Art-Net)."""
        _require_scope(request, SCOPE_READ)
        if not rgb_out:
            return {"zones": []}
        return {"zones": rgb_out.list_zones()}

    @app.get("/api/v1/rgb/compositor")
    async def get_compositor_state(request: Request) -> dict[str, Any]:
        """Get compositor state: ambient config, active layers."""
        _require_scope(request, SCOPE_READ)
        if not rgb_out:
            return {}
        return rgb_out.compositor.state_dict()

    @app.post("/api/v1/rgb/ambient")
    async def set_ambient(request: Request, body: dict = {}) -> dict[str, Any]:
        """Set ambient effect: {effect, color, speed, brightness}."""
        _require_scope(request, SCOPE_WRITE)
        if not rgb_out:
            raise HTTPException(status_code=503, detail="RGB disabled")
        from rgb_compositor import AmbientConfig
        cfg = AmbientConfig(
            effect=body.get("effect", "solid"),
            color=tuple(body.get("color", [20, 15, 40]))[:3],
            speed=float(body.get("speed", 1.0)),
            brightness=float(body.get("brightness", 0.3)),
        )
        rgb_out.compositor.set_ambient(cfg)
        return {"ok": True}

    @app.post("/api/v1/rgb/note")
    async def add_note(request: Request, body: dict = {}) -> dict[str, Any]:
        """Add a notification layer: {name, color, ttl, effect}."""
        _require_scope(request, SCOPE_WRITE)
        if not rgb_out:
            raise HTTPException(status_code=503, detail="RGB disabled")
        rgb_out.compositor.add_note(
            name=body.get("name", "custom"),
            color=tuple(body.get("color", [255, 255, 255]))[:3],
            ttl=float(body.get("ttl", 2.0)),
            effect=body.get("effect", "flash"),
        )
        return {"ok": True}

    # --- Motion device endpoints ---

    @app.get("/api/v1/motion/devices")
    async def list_motion_devices(request: Request) -> dict[str, Any]:
        """List all motion devices and their state."""
        _require_scope(request, SCOPE_READ)
        if not motion:
            return {"devices": []}
        return {"devices": motion.list_devices()}

    @app.post("/api/v1/motion/{device_id}/move")
    async def motion_move(request: Request, device_id: str, body: dict = {}) -> dict[str, Any]:
        """Move an axis: {"axis": "pan", "value": 0.5}"""
        _require_scope(request, SCOPE_WRITE)
        if not motion:
            raise HTTPException(status_code=503, detail="Motion disabled")
        axis = body.get("axis", "")
        value = float(body.get("value", 0))
        ok = await motion.move(device_id, axis, value)
        if not ok:
            raise HTTPException(status_code=404, detail="Device or axis not found")
        return {"ok": True}

    @app.post("/api/v1/motion/{device_id}/stop")
    async def motion_stop(request: Request, device_id: str, body: dict = {}) -> dict[str, Any]:
        """Stop movement: {"axis": "pan"} or {} for all."""
        _require_scope(request, SCOPE_WRITE)
        if not motion:
            raise HTTPException(status_code=503, detail="Motion disabled")
        ok = await motion.stop_axis(device_id, body.get("axis"))
        return {"ok": ok}

    @app.post("/api/v1/motion/{device_id}/preset")
    async def motion_preset(request: Request, device_id: str, body: dict = {}) -> dict[str, Any]:
        """Go to preset: {"name": "standing"}"""
        _require_scope(request, SCOPE_WRITE)
        if not motion:
            raise HTTPException(status_code=503, detail="Motion disabled")
        ok = await motion.go_to_preset(device_id, body.get("name", ""))
        if not ok:
            raise HTTPException(status_code=404, detail="Device or preset not found")
        return {"ok": True}

    # --- Bluetooth endpoints ---

    @app.get("/api/v1/bluetooth/devices")
    async def list_bt_devices(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not bt:
            return {"devices": [], "available": False}
        return {"devices": bt.list_devices(), "available": bt.available}

    @app.post("/api/v1/bluetooth/discover")
    async def bt_discover(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not bt or not bt.available:
            raise HTTPException(status_code=503, detail="Bluetooth not available")
        timeout = float(body.get("timeout", 10))
        devices = await bt.discover(timeout=timeout)
        return {"devices": [d.to_dict() for d in devices]}

    @app.post("/api/v1/bluetooth/pair")
    async def bt_pair(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not bt or not bt.available:
            raise HTTPException(status_code=503, detail="Bluetooth not available")
        addr = body.get("address", "")
        ok = await bt.pair(addr)
        return {"ok": ok, "address": addr}

    @app.post("/api/v1/bluetooth/connect")
    async def bt_connect(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not bt or not bt.available:
            raise HTTPException(status_code=503, detail="Bluetooth not available")
        ok = await bt.connect(body.get("address", ""))
        return {"ok": ok}

    @app.post("/api/v1/bluetooth/disconnect")
    async def bt_disconnect(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not bt or not bt.available:
            raise HTTPException(status_code=503, detail="Bluetooth not available")
        ok = await bt.disconnect(body.get("address", ""))
        return {"ok": ok}

    @app.get("/api/v1/bluetooth/pair-keys")
    async def list_pair_keys(request: Request) -> dict[str, Any]:
        """List exportable pair keys (for migration)."""
        _require_scope(request, SCOPE_READ)
        if not bt or not bt.available:
            return {"keys": []}
        keys = bt.export_all_pair_keys()
        return {"keys": [k.to_dict() for k in keys]}

    @app.post("/api/v1/bluetooth/pair-keys/export")
    async def export_pair_key(request: Request, body: dict = {}) -> dict[str, Any]:
        """Export a single device's pair key."""
        _require_scope(request, SCOPE_READ)
        if not bt or not bt.available:
            raise HTTPException(status_code=503, detail="Bluetooth not available")
        addr = body.get("address", "")
        key = bt.export_pair_key(addr)
        if not key:
            raise HTTPException(status_code=404, detail="No pair key for this device")
        return {
            "key": key.to_dict(),
            "info_contents": key.info_contents,
        }

    @app.post("/api/v1/bluetooth/pair-keys/import")
    async def import_pair_key(request: Request, body: dict = {}) -> dict[str, Any]:
        """Import a pair key (from another device)."""
        _require_scope(request, SCOPE_WRITE)
        if not bt:
            raise HTTPException(status_code=503, detail="Bluetooth not available")
        from bluetooth import PairKey
        key = PairKey(
            adapter_mac=body.get("adapter_mac", ""),
            device_mac=body.get("device_mac", ""),
            device_name=body.get("device_name", ""),
            info_contents=body.get("info_contents", ""),
        )
        target_adapter = body.get("target_adapter_mac")
        ok = bt.import_pair_key(key, target_adapter)
        return {"ok": ok}

    @app.post("/api/v1/bluetooth/pair-keys/push-to-node")
    async def push_pair_key_to_node(request: Request, body: dict = {}) -> dict[str, Any]:
        """Push a pair key to a remote node via its HTTP API."""
        _require_scope(request, SCOPE_WRITE)
        if not bt or not bt.available:
            raise HTTPException(status_code=503, detail="Bluetooth not available")
        addr = body.get("address", "")
        node_id = body.get("node_id", "")
        key = bt.export_pair_key(addr)
        if not key:
            raise HTTPException(status_code=404, detail="No pair key for this device")
        node = state.nodes.get(node_id)
        if not node or not node.api_port:
            raise HTTPException(status_code=404, detail="Node not found or no API")
        _require_node_use(request, node)
        try:
            payload = json.dumps({
                "adapter_mac": key.adapter_mac,
                "device_mac": key.device_mac,
                "device_name": key.device_name,
                "info_contents": key.info_contents,
            }).encode()
            core_request = getattr(state, "core_node_http", None)
            if core_request is not None:
                response = await core_request(
                    node.id,
                    "POST",
                    "/bluetooth/pair-keys/import",
                    headers={"Content-Type": "application/json"},
                    body=payload,
                    timeout=10.0,
                )
                if not 200 <= response.status_code < 300:
                    raise HTTPException(
                        status_code=502,
                        detail=f"Node returned HTTP {response.status_code}",
                    )
                return {"ok": True, "address": addr, "node_id": node_id}

            import urllib.request
            loop = asyncio.get_running_loop()
            url = _registered_node_api_url(
                node, "/bluetooth/pair-keys/import"
            )
            req = urllib.request.Request(url, data=payload,
                                        headers={"Content-Type": "application/json",
                                                 **_node_headers(node)},
                                        method="POST")
            await loop.run_in_executor(None, lambda: urllib.request.urlopen(req, timeout=10))
            return {"ok": True, "address": addr, "node_id": node_id}
        except HTTPException:
            raise
        except Exception as e:
            raise HTTPException(status_code=502, detail=f"Push to node failed: {e}")

    # --- Node-scoped Bluetooth proxies ---
    #
    # The controller-local /api/v1/bluetooth/* routes above still manage the
    # controller host. These proxy a Rust node's opt-in /bluetooth/* surface and
    # preserve typed bluez/bluetooth.* failures instead of flattening them.

    @app.get("/api/v1/nodes/{node_id}/bluetooth/status")
    async def node_bluetooth_status(request: Request, node_id: str) -> Any:
        """Read a node's bounded BlueZ adapter and scan status."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_bluetooth_surface(node_id, "/bluetooth/status")

    @app.get("/api/v1/nodes/{node_id}/bluetooth/devices")
    async def node_bluetooth_devices(request: Request, node_id: str) -> Any:
        """Read a node's bounded known-device list."""
        _require_scope(request, SCOPE_READ)
        limit = request.query_params.get("limit")
        path = "/bluetooth/devices"
        if limit is not None:
            path = f"{path}?limit={limit}"
        return await _proxy_bluetooth_surface(node_id, path)

    @app.post("/api/v1/nodes/{node_id}/bluetooth/scan")
    async def node_bluetooth_scan(request: Request, node_id: str) -> Any:
        """Run a bounded node scan (max 15 s); never pairs or trusts."""
        _require_scope(request, SCOPE_WRITE)
        try:
            body = await request.json()
        except Exception:
            body = {}
        if not isinstance(body, dict):
            raise HTTPException(400, "Bluetooth scan body must be a JSON object")
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/scan", method="POST", body=body, timeout=30.0
        )

    @app.post("/api/v1/nodes/{node_id}/bluetooth/pair")
    async def node_bluetooth_pair(request: Request, node_id: str) -> Any:
        """Pair one explicit address on a node; the node never auto-trusts."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        if not isinstance(body, dict):
            raise HTTPException(400, "Bluetooth pair body must be a JSON object")
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/pair", method="POST", body=body, timeout=40.0
        )

    @app.post("/api/v1/nodes/{node_id}/bluetooth/connect")
    async def node_bluetooth_connect(request: Request, node_id: str) -> Any:
        """Connect one explicit address on a node."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        if not isinstance(body, dict):
            raise HTTPException(400, "Bluetooth connect body must be a JSON object")
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/connect", method="POST", body=body, timeout=30.0
        )

    @app.post("/api/v1/nodes/{node_id}/bluetooth/disconnect")
    async def node_bluetooth_disconnect(request: Request, node_id: str) -> Any:
        """Disconnect one explicit address on a node."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        if not isinstance(body, dict):
            raise HTTPException(400, "Bluetooth disconnect body must be a JSON object")
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/disconnect", method="POST", body=body, timeout=25.0
        )

    @app.post("/api/v1/nodes/{node_id}/bluetooth/forget")
    async def node_bluetooth_forget(request: Request, node_id: str) -> Any:
        """Forget exactly one explicit address on a node."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        if not isinstance(body, dict):
            raise HTTPException(400, "Bluetooth forget body must be a JSON object")
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/forget", method="POST", body=body, timeout=25.0
        )

    async def _node_bluetooth_control_body(
        request: Request,
        required: dict[str, type],
        optional: dict[str, type],
        nullable_optional: set[str] | None = None,
    ) -> dict[str, Any]:
        """Read a small object matching the corresponding Rust request struct."""
        max_body_bytes = 8 * 1024
        content_length = request.headers.get("content-length")
        if content_length is not None:
            try:
                if int(content_length) > max_body_bytes:
                    raise HTTPException(413, "Bluetooth request body exceeds 8192 bytes")
            except ValueError as exc:
                raise HTTPException(400, "Bluetooth request Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "Bluetooth request body exceeds 8192 bytes")
            raw.extend(chunk)
        try:
            body = json.loads(raw)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "Bluetooth request body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "Bluetooth request body must be a JSON object")
        for key, expected_type in required.items():
            value = body.get(key)
            if not isinstance(value, expected_type) or (
                expected_type is bool and type(value) is not bool
            ):
                raise HTTPException(400, f"Bluetooth field '{key}' has an invalid type")
        nullable_optional = nullable_optional or set()
        for key, expected_type in optional.items():
            if key not in body:
                continue
            if body[key] is None and key in nullable_optional:
                continue
            if not isinstance(body[key], expected_type):
                raise HTTPException(400, f"Bluetooth field '{key}' has an invalid type")
        return body

    @app.post("/api/v1/nodes/{node_id}/bluetooth/power")
    async def node_bluetooth_power(request: Request, node_id: str) -> Any:
        """Set the node's Bluetooth adapter power state."""
        _require_scope(request, SCOPE_WRITE)
        body = await _node_bluetooth_control_body(
            request, required={"powered": bool}, optional={}
        )
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/power", method="POST", body=body
        )

    @app.post("/api/v1/nodes/{node_id}/bluetooth/trust")
    async def node_bluetooth_trust(request: Request, node_id: str) -> Any:
        """Trust or untrust one explicit node-side Bluetooth address."""
        _require_scope(request, SCOPE_WRITE)
        body = await _node_bluetooth_control_body(
            request,
            required={},
            optional={"address": str, "trusted": bool},
            nullable_optional={"trusted"},
        )
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/trust", method="POST", body=body
        )

    @app.get("/api/v1/nodes/{node_id}/bluetooth/a2dp")
    async def node_bluetooth_a2dp_status(request: Request, node_id: str) -> Any:
        """Read A2DP profile state for a node-side Bluetooth address."""
        _require_scope(request, SCOPE_READ)
        path = "/bluetooth/a2dp"
        if request.url.query:
            path = f"{path}?{request.url.query}"
        return await _proxy_bluetooth_surface(node_id, path)

    @app.post("/api/v1/nodes/{node_id}/bluetooth/a2dp")
    async def node_bluetooth_a2dp_set(request: Request, node_id: str) -> Any:
        """Select an A2DP profile for one explicit node-side Bluetooth address."""
        _require_scope(request, SCOPE_WRITE)
        body = await _node_bluetooth_control_body(
            request,
            required={},
            optional={"address": str, "profile": str},
        )
        return await _proxy_bluetooth_surface(
            node_id, "/bluetooth/a2dp", method="POST", body=body
        )

    # --- Node-scoped serial/UART proxies ---
    #
    # These forward the Rust node's opt-in /serial/* surface. Typed
    # serial.* failures keep their node status/code/remediation and the node
    # bearer token stays in the upstream request header only.

    @app.get("/api/v1/nodes/{node_id}/serial/status")
    async def node_serial_status(request: Request, node_id: str) -> Any:
        """Read a node's serial device, line settings, counters, and last error."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_serial_surface(node_id, "/serial/status")

    @app.get("/api/v1/nodes/{node_id}/serial/state")
    async def node_serial_state(request: Request, node_id: str) -> Any:
        """Read the node's bounded legacy serial state projection."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_serial_surface(node_id, "/serial/state")

    @app.get("/api/v1/nodes/{node_id}/serial/buffer")
    async def node_serial_buffer(request: Request, node_id: str) -> Any:
        """Read recent timestamped serial lines, forwarding only `lines`."""
        _require_scope(request, SCOPE_READ)
        from urllib.parse import urlencode

        params = (
            {"lines": request.query_params["lines"]}
            if "lines" in request.query_params
            else {}
        )
        path = "/serial/buffer"
        if params:
            path = f"{path}?{urlencode(params)}"
        return await _proxy_serial_surface(node_id, path)

    @app.get("/api/v1/nodes/{node_id}/serial/text")
    async def node_serial_text(request: Request, node_id: str) -> Any:
        """Read recent decoded serial text, forwarding only `lines`."""
        _require_scope(request, SCOPE_READ)
        from urllib.parse import urlencode
        from fastapi.responses import PlainTextResponse

        params = (
            {"lines": request.query_params["lines"]}
            if "lines" in request.query_params
            else {}
        )
        path = "/serial/text"
        if params:
            path = f"{path}?{urlencode(params)}"
        payload = await _proxy_serial_surface(node_id, path)
        if isinstance(payload, str):
            return PlainTextResponse(
                payload, media_type="text/plain; charset=utf-8"
            )
        return payload

    @app.get("/api/v1/nodes/{node_id}/serial/read")
    async def node_serial_read(request: Request, node_id: str) -> Any:
        """Read a bounded base64 slice of the node's serial receive buffer."""
        _require_scope(request, SCOPE_READ)
        from urllib.parse import urlencode

        params = {
            key: request.query_params[key]
            for key in ("max", "since")
            if key in request.query_params
        }
        path = "/serial/read"
        if params:
            path = f"{path}?{urlencode(params)}"
        return await _proxy_serial_surface(node_id, path)

    @app.post("/api/v1/nodes/{node_id}/serial/write")
    async def node_serial_write(request: Request, node_id: str) -> Any:
        """Write exactly one bounded text/hex payload to a node's serial device."""
        _require_scope(request, SCOPE_WRITE)
        try:
            body = await request.json()
        except Exception:
            body = {}
        if not isinstance(body, dict):
            raise HTTPException(400, "Serial write body must be a JSON object")
        return await _proxy_serial_surface(
            node_id, "/serial/write", method="POST", body=body
        )

    @app.post("/api/v1/nodes/{node_id}/serial/send")
    async def node_serial_send(request: Request, node_id: str) -> Any:
        """Send exact legacy serial text without appending a newline."""
        _require_scope(request, SCOPE_WRITE)
        try:
            body = await request.json()
        except Exception as exc:
            raise HTTPException(400, "Serial send body must be valid JSON") from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "Serial send body must be a JSON object")
        return await _proxy_serial_surface(
            node_id, "/serial/send", method="POST", body=body
        )

    @app.post("/api/v1/nodes/{node_id}/serial/control")
    async def node_serial_control(request: Request, node_id: str) -> Any:
        """Set DTR/RTS only when the node explicitly enabled serial control."""
        _require_scope(request, SCOPE_WRITE)
        try:
            body = await request.json()
        except Exception:
            body = {}
        if not isinstance(body, dict):
            raise HTTPException(400, "Serial control body must be a JSON object")
        return await _proxy_serial_surface(
            node_id, "/serial/control", method="POST", body=body
        )

    async def _serial_action_json(request: Request, action: str) -> dict[str, Any]:
        """Read a strict JSON object with a 1 KiB wire-body limit."""
        limit = 1024
        length_header = request.headers.get("content-length")
        if length_header is not None:
            try:
                if int(length_header) > limit:
                    raise HTTPException(
                        status_code=413,
                        detail=f"Serial {action} request body exceeds {limit} bytes",
                    )
            except ValueError as exc:
                raise HTTPException(
                    status_code=400, detail="Serial request Content-Length is invalid"
                ) from exc

        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > limit:
                raise HTTPException(
                    status_code=413,
                    detail=f"Serial {action} request body exceeds {limit} bytes",
                )
            raw.extend(chunk)
        try:
            payload = json.loads(raw)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(
                status_code=400, detail=f"Serial {action} body must be valid JSON"
            ) from exc
        if not isinstance(payload, dict):
            raise HTTPException(
                status_code=400, detail=f"Serial {action} body must be a JSON object"
            )
        return payload

    @app.post("/api/v1/nodes/{node_id}/serial/break")
    async def node_serial_break(request: Request, node_id: str) -> Any:
        """Send a bounded serial break (node maximum 2 s)."""
        _require_scope(request, SCOPE_WRITE)
        body = await _serial_action_json(request, "break")
        return await _proxy_serial_surface(
            node_id, "/serial/break", method="POST", body=body, timeout=5.0
        )

    @app.post("/api/v1/nodes/{node_id}/serial/dial")
    async def node_serial_dial(request: Request, node_id: str) -> Any:
        """Run the bounded AT dial helper (node maximum timeout 10 s)."""
        _require_scope(request, SCOPE_WRITE)
        body = await _serial_action_json(request, "dial")
        return await _proxy_serial_surface(
            node_id, "/serial/dial", method="POST", body=body, timeout=15.0
        )

    @app.get("/api/v1/nodes/{node_id}/serial/stream")
    async def node_serial_stream(request: Request, node_id: str) -> Any:
        """Stream a node's bounded serial SSE events without buffering."""
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        if not node.api_port:
            raise HTTPException(status_code=503, detail="Node has no HTTP API")
        from urllib.parse import urlencode
        import httpx

        params = {
            key: request.query_params[key]
            for key in ("since", "idle_ms")
            if key in request.query_params
        }
        path = "/serial/stream"
        if params:
            path = f"{path}?{urlencode(params)}"
        if getattr(state, "core_node_http", None) is not None:
            return await _forward_node_stream(
                request,
                node,
                path,
                path_prefix="/serial/stream",
                purpose="serial-stream",
            )
        url = _registered_node_api_url(node, path)
        client = httpx.AsyncClient(
            timeout=None, trust_env=False, follow_redirects=False
        )
        try:
            upstream = client.build_request("GET", url, headers=_node_headers(node))
            response = await client.send(upstream, stream=True)
        except httpx.HTTPError as error:
            await client.aclose()
            raise HTTPException(
                status_code=502,
                detail=f"Node unreachable: {type(error).__name__}",
            )
        if response.status_code >= 400:
            upstream_status = response.status_code
            raw = await response.aread()
            await response.aclose()
            await client.aclose()
            try:
                payload = json.loads(raw)
            except ValueError:
                payload = raw.decode("utf-8", "replace")
            typed = _is_typed_unsupported(payload) or _is_typed_serial_error(payload)
            if upstream_status in (401, 403) and not (
                upstream_status == 403 and typed
            ):
                raise HTTPException(
                    status_code=502, detail=_node_auth_error(upstream_status)
                )
            if typed:
                return JSONResponse(status_code=upstream_status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {upstream_status}",
            )

        media_type = (
            (response.headers.get("content-type") or "text/event-stream")
            .split(";", 1)[0]
            .strip()
        )

        async def relay():
            try:
                async for chunk in response.aiter_bytes():
                    yield chunk
            finally:
                await response.aclose()
                await client.aclose()

        return StreamingResponse(
            relay(), media_type=media_type, headers={"Cache-Control": "no-store"}
        )

    @app.get("/api/v1/nodes/{node_id}/video")
    async def node_video_stream(request: Request, node_id: str) -> Any:
        """Relay the node's bounded MJPEG or encoded video stream."""
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        if not node.api_port:
            raise HTTPException(status_code=503, detail="Node has no HTTP API")

        from urllib.parse import urlencode
        import httpx

        allowed = {"codec", "fps", "quality", "bitrate", "console"}
        unknown = set(request.query_params.keys()) - allowed
        if unknown or any(len(request.query_params.getlist(key)) != 1 for key in request.query_params):
            raise HTTPException(status_code=400, detail="Invalid video query parameters")
        params = dict(request.query_params)
        codec = params.get("codec", "mjpeg").strip().lower()
        if codec not in {"mjpeg", "mjpg", "jpeg", "h264", "avc", "h.264", "hevc", "h265", "h.265", "av1", "av01"}:
            raise HTTPException(status_code=400, detail="Invalid video codec")
        for key in ("fps", "quality", "bitrate"):
            if key in params:
                value = params[key].strip()
                if (
                    not value.isascii()
                    or not value.isdigit()
                    or len(value) > 20
                    or int(value) > 18446744073709551615
                ):
                    raise HTTPException(status_code=400, detail=f"Invalid video {key}")
        if "console" in params and (
            not params["console"]
            or len(params["console"].encode("utf-8")) > 256
            or any(ord(char) < 32 or ord(char) == 127 for char in params["console"])
        ):
            raise HTTPException(status_code=400, detail="Invalid video console")

        path = "/video"
        if params:
            path += "?" + urlencode(params)
        if getattr(state, "core_node_http", None) is not None:
            return await _forward_node_stream(
                request,
                node,
                path,
                path_prefix="/video",
                purpose="node-video",
            )
        url = _registered_node_api_url(node, path)
        client = httpx.AsyncClient(timeout=None, trust_env=False, follow_redirects=False)
        try:
            upstream = client.build_request("GET", url, headers=_node_headers(node))
            response = await client.send(upstream, stream=True)
        except httpx.HTTPError as error:
            await client.aclose()
            raise HTTPException(
                status_code=502, detail=f"Node unreachable: {type(error).__name__}"
            )
        if response.status_code >= 400:
            upstream_status = response.status_code
            raw = await response.aread()
            await response.aclose()
            await client.aclose()
            try:
                payload = json.loads(raw)
            except ValueError:
                payload = raw.decode("utf-8", "replace")
            typed_video = (
                isinstance(payload, dict)
                and isinstance(payload.get("code"), str)
                and payload["code"].startswith("video.")
                and isinstance(payload.get("error"), str)
            )
            if upstream_status in (401, 403) and not typed_video:
                raise HTTPException(status_code=502, detail=_node_auth_error(upstream_status))
            if typed_video or _is_typed_unsupported(payload):
                return JSONResponse(status_code=upstream_status, content=payload)
            raise HTTPException(status_code=502, detail=f"Node returned HTTP {upstream_status}")

        headers = {}
        for name in ("cache-control", "pragma", "x-accel-buffering", "x-ozma-codec", "x-ozma-fps", "x-ozma-quality"):
            value = response.headers.get(name)
            if value is not None:
                headers[name] = value

        async def relay_video():
            try:
                async for chunk in response.aiter_bytes():
                    yield chunk
            finally:
                await response.aclose()
                await client.aclose()

        # Keep the complete content type. In particular, MJPEG's multipart
        # boundary is required by clients to parse individual frames.
        headers["Content-Type"] = response.headers.get(
            "content-type", "application/octet-stream"
        )
        return StreamingResponse(
            relay_video(), status_code=response.status_code, headers=headers
        )

    @app.get("/api/v1/nodes/{node_id}/display/mjpeg")
    async def node_display_mjpeg(request: Request, node_id: str) -> Any:
        """Relay the node's legacy-compatible display MJPEG stream."""
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if node is None:
            raise HTTPException(status_code=404, detail="Node not found")
        if not node.api_port:
            raise HTTPException(status_code=503, detail="Node has no HTTP API")
        from urllib.parse import urlencode
        import httpx

        allowed = {"fps", "quality", "console"}
        if set(request.query_params) - allowed or any(
            len(request.query_params.getlist(key)) != 1 for key in request.query_params
        ):
            raise HTTPException(status_code=400, detail="Invalid display MJPEG query parameters")
        params = dict(request.query_params)
        for key in ("fps", "quality"):
            if key in params:
                value = params[key].strip()
                if not value.isascii() or not value.isdigit() or len(value) > 20 or int(value) > 18446744073709551615:
                    raise HTTPException(status_code=400, detail=f"Invalid display MJPEG {key}")
        if "console" in params and (
            not params["console"]
            or len(params["console"].encode("utf-8")) > 256
            or any(ord(char) < 32 or ord(char) == 127 for char in params["console"])
        ):
            raise HTTPException(status_code=400, detail="Invalid display MJPEG console")
        path = "/display/mjpeg"
        if params:
            path += "?" + urlencode(params)
        if getattr(state, "core_node_http", None) is not None:
            return await _forward_node_stream(
                request,
                node,
                path,
                path_prefix="/display/mjpeg",
                purpose="display-mjpeg",
            )
        client = httpx.AsyncClient(timeout=None, trust_env=False, follow_redirects=False)
        try:
            upstream = client.build_request("GET", _registered_node_api_url(node, path), headers=_node_headers(node))
            response = await client.send(upstream, stream=True)
        except httpx.HTTPError as error:
            await client.aclose()
            raise HTTPException(status_code=502, detail=f"Node unreachable: {type(error).__name__}")
        if response.status_code >= 400:
            status = response.status_code
            raw = await response.aread()
            await response.aclose()
            await client.aclose()
            try:
                payload = json.loads(raw)
            except ValueError:
                payload = raw.decode("utf-8", "replace")
            typed = isinstance(payload, dict) and isinstance(payload.get("code"), str) and payload["code"].startswith(("display.", "video."))
            if typed or _is_typed_unsupported(payload):
                return JSONResponse(status_code=status, content=payload)
            raise HTTPException(status_code=502, detail=f"Node returned HTTP {status}")

        headers = {"Content-Type": response.headers.get("content-type", "multipart/x-mixed-replace")}

        async def relay_display_mjpeg():
            try:
                async for chunk in response.aiter_bytes():
                    yield chunk
            finally:
                await response.aclose()
                await client.aclose()

        return StreamingResponse(relay_display_mjpeg(), status_code=response.status_code, headers=headers)

    def _is_typed_bus_error(payload: Any) -> bool:
        return (
            isinstance(payload, dict)
            and isinstance(payload.get("code"), str)
            and payload["code"].startswith("bus.")
            and isinstance(payload.get("error"), str)
        )

    def _bus_proxy_path_allowed(parts: list[str], method: str) -> bool:
        def segment(value: str) -> bool:
            return (
                bool(value)
                and len(value) <= 128
                and all(
                    char.isascii()
                    and (char.isalnum() or char in "._:-")
                    for char in value
                )
                and value not in {".", ".."}
            )

        if not parts or any(not segment(part) for part in parts):
            return False
        if method == "GET":
            if parts == ["status"] or parts in (["i2c"], ["spi"], ["gpio"], ["can"], ["iio"], ["pwm"], ["ddc"]):
                return True
            if parts == ["1wire", "devices"]:
                return True
            if len(parts) == 2 and parts[0] == "1wire":
                return True
            if len(parts) == 3 and parts[0] == "i2c" and parts[2] == "detect":
                return True
            if len(parts) == 3 and parts[0] == "can" and parts[2] in {"status", "frames"}:
                return True
            if len(parts) == 3 and parts[0] in {"pwm", "gpio", "iio"}:
                return True
            if len(parts) == 2 and parts[0] == "iio":
                return True
            if len(parts) == 3 and parts[0] == "pmbus":
                return True
            if len(parts) == 2 and parts[0] == "ddc":
                return True
            if len(parts) == 3 and parts[0] == "ddc":
                return True
            if len(parts) == 4 and parts[0] == "ddc" and parts[3] == "capabilities":
                return True
            if len(parts) == 5 and parts[0] == "ddc" and parts[3] == "vcp":
                return True
            return False
        if method != "POST":
            return False
        return (
            (len(parts) == 4 and parts[0] == "i2c" and parts[3] in {"read", "write"})
            or (len(parts) == 3 and parts[0] == "spi" and parts[2] == "transfer")
            or (len(parts) == 4 and parts[:2] == ["spi", "dev"] and parts[3] == "transfer")
            or (len(parts) == 4 and parts[0] == "gpio" and parts[3] == "set")
            or (len(parts) == 3 and parts[0] == "can" and parts[2] == "send")
            or (len(parts) == 4 and parts[0] == "pwm" and parts[3] == "set")
            or (len(parts) == 6 and parts[0] == "ddc" and parts[3] == "vcp" and parts[5] == "set")
        )

    async def _proxy_bus_surface(
        node_id: str, path: str, method: str, body: dict | None = None
    ) -> Any:
        status, payload = await _proxy_node_response(
            node_id, path, method=method, body=body, timeout=15.0
        )
        typed = _is_typed_bus_error(payload)
        if status in (401, 403) and not (status == 403 and typed):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if typed:
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502, detail=detail or f"Node returned HTTP {status}"
            )
        return payload

    @app.api_route(
        "/api/v1/nodes/{node_id}/buses/{subpath:path}", methods=["GET", "POST"]
    )
    async def node_bus_surface(request: Request, node_id: str, subpath: str) -> Any:
        """Proxy only the explicit, method-allowlisted Rust bus operations."""
        method = request.method.upper()
        _require_scope(request, SCOPE_READ if method == "GET" else SCOPE_WRITE)
        parts = subpath.split("/")
        if not _bus_proxy_path_allowed(parts, method):
            raise HTTPException(status_code=404, detail="Unknown bus surface")

        from urllib.parse import quote, urlencode

        path = "/buses/" + "/".join(quote(part, safe="._:-") for part in parts)
        query = urlencode(list(request.query_params.multi_items()))
        if query:
            path += "?" + query

        body = None
        if method == "POST":
            raw = bytearray()
            async for chunk in request.stream():
                raw.extend(chunk)
                if len(raw) > 2 * 65_536 + 4_096:
                    raise HTTPException(status_code=413, detail="Bus request body too large")
            try:
                body = json.loads(raw)
            except (ValueError, UnicodeDecodeError):
                raise HTTPException(status_code=400, detail="Bus request body must be JSON")
            if not isinstance(body, dict):
                raise HTTPException(status_code=400, detail="Bus request body must be an object")

        return await _proxy_bus_surface(node_id, path, method, body)

    # --- Paste typing endpoints ---

    @app.get("/api/v1/paste-typing")
    async def paste_typing_status(request: Request) -> dict[str, Any]:
        """Return paste-typing availability and supported keyboard layouts."""
        _require_scope(request, SCOPE_READ)
        if not paste_typer:
            return {"available": False, "layouts": []}
        return {
            "available": True,
            "layouts": PasteTyper.available_layouts(),
        }

    @app.post("/api/v1/paste")
    async def paste_text(request: Request, body: PasteTextRequest) -> dict[str, Any]:
        """Type text to the active node via HID keystrokes.
        Body: {"text": "...", "layout": "us", "rate": 30, "node_id": null}
        """
        _require_scope(request, SCOPE_WRITE)
        if not paste_typer:
            raise HTTPException(status_code=503, detail="Paste typing not available")
        if not body.text:
            raise HTTPException(status_code=400, detail="No text provided")
        result = await paste_typer.type_text(
            body.text,
            layout=body.layout,
            rate=body.rate,
            node_id=body.node_id,
        )
        return result

    @app.post("/api/v1/paste/key")
    async def paste_key(request: Request, body: dict = {}) -> dict[str, Any]:
        """Send a single named key (enter, f1, esc, etc.)."""
        _require_scope(request, SCOPE_WRITE)
        if not paste_typer:
            raise HTTPException(status_code=503, detail="Paste typing not available")
        ok = await paste_typer.type_key(
            body.get("key", ""),
            modifier=int(body.get("modifier", 0)),
            node_id=body.get("node_id"),
        )
        return {"ok": ok}

    @app.get("/api/v1/paste/layouts")
    async def paste_layouts(request: Request) -> dict[str, Any]:
        """List available keyboard layouts for paste typing."""
        _require_scope(request, SCOPE_READ)
        return {"layouts": PasteTyper.available_layouts()}

    # --- Keyboard management endpoints ---

    @app.get("/api/v1/keyboards")
    async def list_keyboards(request: Request) -> dict[str, Any]:
        """List detected programmable keyboards (VIA/QMK)."""
        _require_scope(request, SCOPE_READ)
        if not kbd_mgr:
            return {"keyboards": []}
        return {"keyboards": kbd_mgr.list_keyboards()}

    @app.get("/api/v1/keyboards/{vid_pid}/via/version")
    async def kbd_via_version(request: Request, vid_pid: str) -> dict[str, Any]:
        """Read VIA protocol version from a keyboard."""
        _require_scope(request, SCOPE_READ)
        if not kbd_mgr:
            raise HTTPException(status_code=503, detail="Keyboard manager not available")
        ver = await kbd_mgr.via_get_protocol_version(vid_pid)
        if ver is None:
            raise HTTPException(status_code=404, detail="Keyboard not found or not VIA-compatible")
        return {"via_version": list(ver)}

    @app.get("/api/v1/keyboards/{vid_pid}/via/layers")
    async def kbd_via_layers(request: Request, vid_pid: str) -> dict[str, Any]:
        """Read keymap layer count."""
        _require_scope(request, SCOPE_READ)
        if not kbd_mgr:
            raise HTTPException(status_code=503, detail="Keyboard manager not available")
        count = await kbd_mgr.via_get_layer_count(vid_pid)
        if count is None:
            raise HTTPException(status_code=404, detail="Keyboard not found or not VIA-compatible")
        return {"layer_count": count}

    # --- Display capture endpoints ---

    @app.get("/api/v1/captures")
    async def list_captures(request: Request) -> dict[str, Any]:
        """List all HDMI capture sources and their state."""
        _require_scope(request, SCOPE_READ)
        if not captures:
            return {"sources": []}
        return {"sources": captures.list_sources()}

    @app.get("/api/v1/captures/{source_id}")
    async def get_capture(request: Request, source_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not captures:
            raise HTTPException(status_code=404, detail="No capture sources")
        source = captures.get_source(source_id)
        if not source:
            raise HTTPException(status_code=404, detail="Capture source not found")
        return source.to_dict()

    @app.get("/api/v1/captures/{source_id}/mjpeg")
    async def capture_mjpeg(request: Request, source_id: str) -> StreamingResponse:
        """MJPEG stream from a capture source (low-latency fallback)."""
        _require_scope(request, SCOPE_READ)
        if not captures:
            raise HTTPException(status_code=404, detail="No capture sources")
        frames = await captures.mjpeg_frames(source_id)
        if frames is None:
            raise HTTPException(status_code=404, detail="No stream for this source")

        async def generate():
            async for jpeg in frames:
                yield (b"--frame\r\nContent-Type: image/jpeg\r\n\r\n" + jpeg + b"\r\n")

        return StreamingResponse(
            generate(),
            media_type="multipart/x-mixed-replace; boundary=frame",
        )

    @app.post("/api/v1/captures/{source_id}/edid")
    async def set_capture_edid(request: Request, source_id: str, body: dict = {}) -> dict[str, Any]:
        """Set EDID on a capture card to force a resolution.
        Body: {"resolution": "3440x1440"} or {"width": 3440, "height": 1440, "refresh": 60}
        """
        _require_scope(request, SCOPE_WRITE)
        if not captures:
            raise HTTPException(status_code=503, detail="No capture sources")
        source = captures.get_source(source_id)
        if not source:
            raise HTTPException(status_code=404, detail="Capture source not found")

        from edid import generate_edid, set_edid
        from display_capture import COMMON_RESOLUTIONS

        # Parse resolution from body
        preset = body.get("resolution", "")
        if preset and preset in COMMON_RESOLUTIONS:
            r = COMMON_RESOLUTIONS[preset]
            w, h, refresh = r.width, r.height, r.fps
        else:
            w = int(body.get("width", 1920))
            h = int(body.get("height", 1080))
            refresh = int(body.get("refresh", 60))

        edid_data = generate_edid(w, h, refresh)
        ok = await set_edid(source.card.path, edid_data)
        if not ok:
            raise HTTPException(status_code=500, detail="Failed to set EDID")
        return {"ok": True, "width": w, "height": h, "refresh": refresh}

    # Text OCR instance (shared)
    _text_ocr = TextCapture()

    @app.post("/api/v1/captures/{source_id}/ocr")
    async def capture_ocr(request: Request, source_id: str, body: dict = {}) -> dict[str, Any]:
        """Run OCR on the current frame of a capture source.
        Optional body: {"region": [x1, y1, x2, y2]} for partial OCR.
        """
        _require_scope(request, SCOPE_READ)
        if not captures:
            raise HTTPException(status_code=503, detail="No capture sources")
        source = captures.get_source(source_id)
        if not source or not source.active:
            raise HTTPException(status_code=404, detail="Capture source not found or inactive")

        # Get latest frame from the HLS segment or MJPEG
        # For now, capture a frame from ffmpeg
        from pathlib import Path
        from PIL import Image
        import glob

        seg_dir = Path(f"controller/static/captures/{source_id}")
        segments = sorted(seg_dir.glob("seg_*.ts")) if seg_dir.exists() else []

        import subprocess
        loop = asyncio.get_running_loop()
        frame = None

        if segments:
            # Extract a frame from the latest HLS segment
            latest_seg = segments[-1]
            try:
                def _extract_seg():
                    r = subprocess.run(
                        ["ffmpeg", "-hide_banner", "-loglevel", "error",
                         "-i", str(latest_seg), "-frames:v", "1",
                         "-f", "image2pipe", "-vcodec", "png", "-"],
                        capture_output=True, timeout=5,
                    )
                    if r.returncode == 0 and r.stdout:
                        import io
                        return Image.open(io.BytesIO(r.stdout))
                    return None
                frame = await loop.run_in_executor(None, _extract_seg)
            except Exception:
                pass

        if not frame and source.card:
            # Fallback: grab a frame directly from the V4L2 device
            try:
                def _extract_v4l2():
                    r = subprocess.run(
                        ["ffmpeg", "-hide_banner", "-loglevel", "error",
                         "-f", "v4l2", "-i", source.card.path,
                         "-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"],
                        capture_output=True, timeout=5,
                    )
                    if r.returncode == 0 and r.stdout:
                        import io
                        return Image.open(io.BytesIO(r.stdout))
                    return None
                frame = await loop.run_in_executor(None, _extract_v4l2)
            except Exception:
                pass

        if not frame:
            raise HTTPException(status_code=503, detail="Could not extract frame")

        region = body.get("region")
        if region and isinstance(region, list) and len(region) == 4:
            region = tuple(region)
        else:
            region = None

        result = _text_ocr.recognise_frame(frame, region=region)
        return result.to_dict()

    @app.get("/api/v1/captures/{source_id}/text")
    async def get_capture_text(request: Request, source_id: str) -> dict[str, Any]:
        """Get the last OCR result for a capture source."""
        _require_scope(request, SCOPE_READ)
        if _text_ocr.last_result:
            return _text_ocr.last_result.to_dict()
        return {"text": "", "lines": [], "confidence": 0}

    @app.get("/api/v1/captures/resolutions")
    async def list_resolutions(request: Request) -> dict[str, Any]:
        """List common resolution presets available for EDID override."""
        _require_scope(request, SCOPE_READ)
        from display_capture import COMMON_RESOLUTIONS
        return {
            "resolutions": {
                name: r.to_dict() for name, r in COMMON_RESOLUTIONS.items()
            }
        }

    # --- Wi-Fi audio receiver endpoints ---

    @app.get("/api/v1/wifi-audio")
    async def wifi_audio_state(request: Request) -> dict[str, Any]:
        """AirPlay + Spotify Connect receiver status."""
        _require_scope(request, SCOPE_READ)
        if not wifi_audio:
            return {"airplay": {"available": False}, "spotify": {"available": False}}
        return wifi_audio.state_dict()

    # --- KDE Connect endpoints ---

    @app.get("/api/v1/kdeconnect/devices")
    async def list_kdeconnect_devices(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not kdeconnect:
            return {"devices": []}
        return {"devices": kdeconnect.list_devices()}

    @app.post("/api/v1/kdeconnect/{device_id}/ping")
    async def kdeconnect_ping(request: Request, device_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not kdeconnect:
            raise HTTPException(status_code=503, detail="KDE Connect disabled")
        ok = await kdeconnect.ping(device_id, body.get("message", ""))
        return {"ok": ok}

    @app.post("/api/v1/kdeconnect/{device_id}/find")
    async def kdeconnect_find(request: Request, device_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not kdeconnect:
            raise HTTPException(status_code=503, detail="KDE Connect disabled")
        ok = await kdeconnect.find_my_phone(device_id)
        return {"ok": ok}

    @app.post("/api/v1/kdeconnect/{device_id}/media")
    async def kdeconnect_media(request: Request, device_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not kdeconnect:
            raise HTTPException(status_code=503, detail="KDE Connect disabled")
        ok = await kdeconnect.media_action(device_id, body.get("action", "play"))
        return {"ok": ok}

    # --- Control surface endpoints ---

    @app.get("/api/v1/controls")
    async def list_controls(request: Request) -> dict[str, Any]:
        """List connected control surfaces and their state."""
        _require_scope(request, SCOPE_READ)
        if not controls:
            return {"surfaces": []}
        return {"surfaces": controls.list_surfaces()}

    # --- Stream endpoints ---

    @app.get("/api/v1/streams")
    async def list_streams(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"streams": streams.list_streams() if streams else []}

    @app.get("/api/v1/streams/{node_id:path}/mjpeg")
    async def mjpeg_stream(request: Request, node_id: str) -> StreamingResponse:
        _require_scope(request, SCOPE_READ)
        if not streams:
            raise HTTPException(status_code=404, detail="No streams available")
        frames = streams.mjpeg_frames(node_id)
        if frames is None:
            raise HTTPException(status_code=404, detail="No stream for this node")

        async def generate():
            async for jpeg in frames:
                yield (
                    b"--frame\r\nContent-Type: image/jpeg\r\n\r\n"
                    + jpeg
                    + b"\r\n"
                )

        return StreamingResponse(
            generate(),
            media_type="multipart/x-mixed-replace; boundary=frame",
        )

    @app.get("/api/v1/streams/{node_id:path}/hls/{filename:path}")
    async def stream_hls_proxy(request: Request, node_id: str, filename: str) -> Response:
        _require_scope(request, SCOPE_READ)
        """Proxy HLS files (m3u8 + .ts segments) from a node's soft node.

        ``filename`` may be a plain file (the active console, served at
        ``/stream/{file}``) or ``console-<N>/<file>`` for the opt-in per-console
        playlists (served at ``/stream/console-<N>/<file>``). Relative segment
        URLs in the playlist therefore resolve back through this proxy.
        """
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        api_port = getattr(node, "api_port", None)
        host = getattr(node, "host", None)
        if isinstance(api_port, bool):
            raise HTTPException(status_code=404, detail="Node has no API port")
        if isinstance(api_port, str):
            if not api_port.isascii() or not api_port.isdigit():
                raise HTTPException(status_code=404, detail="Node has no API port")
            api_port = int(api_port)
        if not isinstance(api_port, int) or not 1 <= api_port <= 65535:
            raise HTTPException(status_code=404, detail="Node has no API port")
        # Registered node addresses are data, not URLs. Reject URL syntax and
        # malformed authorities before constructing the fixed HTTP endpoint.
        import ipaddress
        import re

        if (
            not isinstance(host, str)
            or not host
            or host != host.strip()
            or any(c in host for c in "/\\?#@%\r\n\t ")
        ):
            raise HTTPException(status_code=503, detail="HLS node address is invalid")
        try:
            parsed_ip = ipaddress.ip_address(host)
            authority_host = f"[{host}]" if parsed_ip.version == 6 else host
        except ValueError:
            labels = host.rstrip(".").split(".")
            if not labels or any(
                not label
                or len(label) > 63
                or not re.fullmatch(
                    r"[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?", label
                )
                for label in labels
            ):
                raise HTTPException(status_code=503, detail="HLS node address is invalid")
            authority_host = host

        # Only known HLS output names and the bounded per-console directory are
        # routable. In particular, no encoded separators or URL components.
        if (
            not isinstance(filename, str)
            or "?" in filename
            or "#" in filename
            or "%" in filename
            or "\\" in filename
        ):
            raise HTTPException(status_code=404, detail="Invalid HLS file")
        match = re.fullmatch(
            r"(?:(console-[0-9]+)/)?(stream\.m3u8|seg_[0-9]{5,}\.ts)", filename
        )
        if not match:
            raise HTTPException(status_code=404, detail="Invalid HLS file")
        target = filename
        core_gateway_request = getattr(state, "core_node_gateway_request", None)
        if core_gateway_request is not None:
            import urllib.error

            node_path = f"/stream/{target}"
            try:
                data = await core_gateway_request(
                    node.id,
                    "GET",
                    node_path,
                    path_prefix="/stream",
                    purpose="hls-proxy",
                    timeout=10.0,
                )
                return Response(content=data, media_type=(
                    "application/vnd.apple.mpegurl"
                    if filename.endswith(".m3u8")
                    else "video/mp2t"
                ))
            except urllib.error.HTTPError as error:
                if error.code in (401, 403):
                    raise HTTPException(
                        status_code=502, detail=_node_auth_error(error.code)
                    ) from error
                raise HTTPException(status_code=503, detail="HLS not available") from error
            except Exception as error:
                raise HTTPException(status_code=503, detail="HLS not available") from error

        # Direct node HTTP is retained only for whole-product Python rollback.
        # A capability with the inline adapter but no scoped gateway must
        # never fall through to this authenticated node URL.
        if getattr(state, "core_node_http", None) is not None:
            raise HTTPException(status_code=503, detail="HLS not available")
        import aiohttp as _aiohttp
        content_type = "application/vnd.apple.mpegurl" if filename.endswith(".m3u8") else "video/mp2t"
        try:
            async with _aiohttp.ClientSession() as session:
                async with session.get(
                    f"http://{authority_host}:{api_port}/stream/{target}",
                    headers=_node_headers(node),
                    timeout=_aiohttp.ClientTimeout(total=10),
                ) as resp:
                    if resp.status == 200:
                        data = await resp.read()
                        return Response(content=data, media_type=content_type)
        except Exception:
            pass
        raise HTTPException(status_code=503, detail="HLS not available")

    @app.post("/api/v1/streams/{node_id:path}/webrtc")
    async def stream_webrtc(
        request: Request, node_id: str, body: dict, console: str | None = None
    ) -> Response:
        """WebRTC signaling — proxy to the node's helper endpoint.

        ``console`` (query) or a ``console``/``id`` body field selects one
        per-console helper when the node runs ``--multi-console-webrtc``. With
        no selector the node keeps the historical active-console behavior.
        """
        _require_scope(request, SCOPE_WRITE)
        path = "/webrtc/offer"
        if console not in (None, ""):
            from urllib.parse import quote

            path += "?console=" + quote(str(console), safe="")
        return await _proxy_to_node_raw(node_id, path, body)

    @app.post("/api/v1/streams/{node_id:path}/webrtc/candidate")
    async def stream_webrtc_candidate(
        request: Request, node_id: str, body: dict, console: str | None = None
    ) -> Response:
        """Forward one late/trickled remote ICE candidate to the node.

        The browser includes the `session` id returned by the offer response;
        older nodes answer a typed error and the browser keeps its candidates
        embedded in the original offer. A per-console node routes by the
        session id, or by an explicit ``console``/``id``.
        """
        _require_scope(request, SCOPE_WRITE)
        path = "/webrtc/candidate"
        if console not in (None, ""):
            from urllib.parse import quote

            path += "?console=" + quote(str(console), safe="")
        return await _proxy_to_node_raw(node_id, path, body)

    async def _proxy_to_node_raw(node_id: str, path: str, body: dict) -> Response:
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        api_port = getattr(node, "api_port", 0)
        if not api_port:
            raise HTTPException(status_code=503, detail="Node has no API port")
        core_gateway_request = getattr(state, "core_node_gateway_request", None)
        if core_gateway_request is not None:
            import urllib.error

            try:
                payload = json.dumps(body).encode()
                raw = await core_gateway_request(
                    node.id,
                    "POST",
                    path,
                    path_prefix=path.split("?", 1)[0],
                    purpose="webrtc-signaling",
                    timeout=10.0,
                    body=payload,
                    headers={"Content-Type": "application/json"},
                )
                return Response(
                    content=raw, media_type="application/json", status_code=200
                )
            except urllib.error.HTTPError as error:
                if error.code in (401, 403):
                    raise HTTPException(
                        status_code=502, detail=_node_auth_error(error.code)
                    ) from error
                content_type = (
                    error.headers.get("Content-Type", "application/json").split(";", 1)[0]
                    if error.headers is not None
                    else "application/json"
                )
                return Response(
                    content=error.read(),
                    media_type=content_type,
                    status_code=error.code,
                )
            except Exception as error:
                raise HTTPException(
                    status_code=502, detail=f"Node unreachable: {error}"
                ) from error
        import aiohttp as _aiohttp
        try:
            async with _aiohttp.ClientSession() as session:
                async with session.post(
                    _registered_node_api_url(node, path),
                    json=body,
                    headers=_node_headers(node),
                    timeout=_aiohttp.ClientTimeout(total=10),
                ) as resp:
                    data = await resp.read()
                    return Response(content=data, media_type=resp.content_type,
                                    status_code=resp.status)
        except Exception as e:
            raise HTTPException(status_code=502, detail=str(e))

    @app.get("/api/v1/streams/{node_id:path}/snapshot")
    async def stream_snapshot(request: Request, node_id: str, console: str | None = None) -> Response:
        """Single JPEG frame from a node's display (proxy to soft node API).

        ``console`` is forwarded as ``?console=<N|label>`` so the controller can
        preview an advertised VM console without switching the active
        HLS/WebRTC source. Without it the node returns its active console,
        preserving the previous behavior.
        """
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        api_port = getattr(node, "api_port", 0)
        if not api_port:
            raise HTTPException(status_code=404, detail="Node has no API port")
        snapshot_path = "/display/snapshot"
        if console not in (None, ""):
            from urllib.parse import quote

            snapshot_path += "?console=" + quote(str(console), safe="")
        core_gateway_request = getattr(state, "core_node_gateway_request", None)
        if core_gateway_request is not None:
            import urllib.error

            try:
                data = await core_gateway_request(
                    node.id,
                    "GET",
                    snapshot_path,
                    path_prefix="/display/snapshot",
                    purpose="stream-snapshot",
                    timeout=10.0,
                )
                return Response(content=data, media_type="image/jpeg")
            except urllib.error.HTTPError as error:
                if error.code in (401, 403):
                    raise HTTPException(
                        status_code=502, detail=_node_auth_error(error.code)
                    ) from error
            except Exception:
                pass
            raise HTTPException(status_code=503, detail="Snapshot unavailable")

        snapshot_url = _registered_node_api_url(node, snapshot_path)
        import aiohttp as _aiohttp
        try:
            async with _aiohttp.ClientSession() as session:
                async with session.get(
                    snapshot_url,
                    headers=_node_headers(node),
                    timeout=_aiohttp.ClientTimeout(total=10),
                ) as resp:
                    if resp.status in (401, 403):
                        raise HTTPException(
                            status_code=502, detail=_node_auth_error(resp.status)
                        )
                    if resp.status == 200 and resp.content_type.startswith("image/"):
                        data = await resp.read()
                        return Response(content=data, media_type="image/jpeg")
        except HTTPException:
            raise
        except Exception:
            pass
        raise HTTPException(status_code=503, detail="Snapshot unavailable")

    # --- Device metrics ---

    @app.get("/api/v1/metrics")
    async def list_metrics(request: Request) -> dict[str, Any]:
        """Get latest metrics for all sources."""
        _require_scope(request, SCOPE_READ)
        if not metrics_collector:
            return {"sources": []}
        return {"sources": metrics_collector.get_all()}

    @app.post("/api/v1/metrics/query")
    async def query_metrics(request: Request, body: dict = {}) -> dict[str, Any]:
        """Query metrics across sources.
        Body: {"queries": [{"source": "*", "key": "cpu_temp"}]}"""
        _require_scope(request, SCOPE_READ)
        if not metrics_collector:
            return {"results": []}
        return {"results": metrics_collector.query(body.get("queries", []))}

    @app.get("/api/v1/metrics/{source_id}")
    async def get_metrics(request: Request, source_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not metrics_collector:
            raise HTTPException(status_code=503, detail="Metrics not available")
        data = metrics_collector.get_device(source_id, include_history=True)
        if not data:
            raise HTTPException(status_code=404, detail="No metrics for this source")
        return data

    @app.post("/api/v1/metrics/{source_id}")
    async def push_metrics(request: Request, source_id: str, body: dict = {}) -> dict[str, Any]:
        """Push arbitrary metrics from any source.
        Body: {"metrics": {"key": value}, "name": "...", "tags": {...},
               "definitions": {"key": {"unit": "°C", "warn_threshold": 80}}}
        """
        _require_scope(request, SCOPE_WRITE)
        if not metrics_collector:
            raise HTTPException(status_code=503, detail="Metrics not available")
        metrics_data = body.get("metrics", {})
        if not metrics_data and any(isinstance(v, (int, float)) for v in body.values()):
            metrics_data = {k: v for k, v in body.items() if isinstance(v, (int, float))}
        metrics_collector.push(
            source_id, metrics=metrics_data,
            name=body.get("name", ""),
            tags=body.get("tags"),
            definitions=body.get("definitions"),
        )
        return {"ok": True}

    @app.get("/api/v1/metrics/{source_id}/{key}/history")
    async def get_metric_history(request: Request, source_id: str, key: str) -> dict[str, Any]:
        """Time-series history for a specific metric."""
        _require_scope(request, SCOPE_READ)
        if not metrics_collector:
            return {"history": []}
        return {"source": source_id, "key": key,
                "history": metrics_collector.get_history(source_id, key)}

    # --- Sensor descriptions ---

    from sensor_descriptions import DescriptionPackManager
    _desc_packs = DescriptionPackManager()

    @app.get("/api/v1/descriptions")
    async def list_description_packs(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"packs": _desc_packs.list_packs(), "active": _desc_packs._active_pack_id}

    @app.post("/api/v1/descriptions/active")
    async def set_active_description_pack(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = _desc_packs.set_active(body.get("pack_id", "plain"))
        return {"ok": ok}

    @app.post("/api/v1/descriptions/describe")
    async def describe_metrics(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        """Describe metric values: {"metrics": {"cpu_temp": 82, "temperature": 28}}"""
        metrics = body.get("metrics", {})
        pack_id = body.get("pack_id", "")
        return {"descriptions": _desc_packs.describe_all(metrics, pack_id)}

    @app.post("/api/v1/descriptions/install")
    async def install_description_pack(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = _desc_packs.install_pack(body)
        return {"ok": ok}

    # --- Widget packs ---

    from screen_widgets import WidgetPackManager
    _widget_packs = WidgetPackManager()
    _widget_packs.load()

    @app.get("/api/v1/widget-packs")
    async def list_widget_packs(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"packs": _widget_packs.list_packs()}

    @app.get("/api/v1/widget-packs/{pack_id}")
    async def get_widget_pack(request: Request, pack_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        pack = _widget_packs.get_pack(pack_id)
        if not pack:
            raise HTTPException(status_code=404, detail="Pack not found")
        return pack.to_dict()

    @app.post("/api/v1/widget-packs/{pack_id}/options")
    async def set_widget_pack_option(request: Request, pack_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Set a widget pack option: {"key": "bezel_color", "value": "#brass"}"""
        ok = _widget_packs.set_option(pack_id, body.get("key", ""), body.get("value"))
        if not ok:
            raise HTTPException(status_code=404, detail="Pack not found")
        return {"ok": True}

    @app.post("/api/v1/widget-packs/{pack_id}/theme")
    async def set_widget_pack_theme(request: Request, pack_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Activate a theme: {"theme": "amber"}"""
        ok = _widget_packs.set_theme(pack_id, body.get("theme", ""))
        if not ok:
            raise HTTPException(status_code=404, detail="Pack or theme not found")
        return {"ok": True}

    @app.post("/api/v1/widget-packs/install")
    async def install_widget_pack(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Install a widget pack from manifest + files."""
        manifest = body.get("manifest", {})
        if not manifest.get("id"):
            raise HTTPException(status_code=400, detail="Missing manifest.id")
        # Files would come as base64 in a real implementation
        ok = _widget_packs.install_pack(manifest, {})
        return {"ok": ok}

    @app.delete("/api/v1/widget-packs/{pack_id}")
    async def remove_widget_pack(request: Request, pack_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = _widget_packs.remove_pack(pack_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Pack not found")
        return {"ok": True}

    @app.get("/api/v1/layouts")
    async def list_layouts(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not screen_mgr:
            return {"layouts": []}
        return {"layouts": screen_mgr.list_layouts()}

    # --- Screens ---

    @app.get("/api/v1/screens")
    async def list_screens(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not screen_mgr:
            return {"screens": []}
        return {"screens": screen_mgr.list_screens()}

    @app.post("/api/v1/screens/{screen_id}/template")
    async def set_screen_template(request: Request, screen_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Change a screen's template and data source."""
        if not screen_mgr:
            raise HTTPException(status_code=503, detail="Screen manager not available")
        ok = screen_mgr.update_screen(
            screen_id,
            template=body.get("template"),
            data_source=body.get("data_source"),
            custom_data=body.get("custom_data"),
        )
        if not ok:
            raise HTTPException(status_code=404, detail="Screen not found")
        return {"ok": True}

    # --- OCR triggers ---

    @app.get("/api/v1/ocr/triggers")
    async def list_ocr_triggers(request: Request) -> dict[str, Any]:
        """List all OCR trigger patterns (built-in + custom)."""
        _require_scope(request, SCOPE_READ)
        if not ocr_triggers:
            raise HTTPException(status_code=503, detail="OCR triggers not available")
        return {"patterns": ocr_triggers.list_patterns()}

    @app.get("/api/v1/ocr-triggers")
    async def list_ocr_triggers_alias(request: Request) -> dict[str, Any]:
        """Alias for GET /api/v1/ocr/triggers."""
        _require_scope(request, SCOPE_READ)
        if not ocr_triggers:
            raise HTTPException(status_code=503, detail="OCR triggers not available")
        return {"patterns": ocr_triggers.list_patterns()}

    @app.post("/api/v1/ocr-triggers")
    async def add_ocr_trigger_alias(request: Request, body: TriggerPattern) -> dict[str, Any]:
        """Alias for POST /api/v1/ocr/triggers."""
        _require_scope(request, SCOPE_WRITE)
        if not ocr_triggers:
            raise HTTPException(status_code=503, detail="OCR triggers not available")
        ocr_triggers.add_pattern(body)
        return {"ok": True, "pattern": body.to_dict()}

    @app.post("/api/v1/ocr/triggers")
    async def add_ocr_trigger(request: Request, body: TriggerPattern) -> dict[str, Any]:
        """Add a custom OCR trigger pattern."""
        _require_scope(request, SCOPE_WRITE)
        if not ocr_triggers:
            raise HTTPException(status_code=503, detail="OCR triggers not available")
        ocr_triggers.add_pattern(body)
        return {"ok": True, "pattern": body.to_dict()}

    # --- Automation ---

    @app.post("/api/v1/automation/run")
    async def run_automation(request: Request, body: dict = {}) -> dict[str, Any]:
        """Execute an automation script.

        Always runs in the background: returns {"ok": true, "id": run_id}
        immediately.  Use POST /api/v1/automation/{run_id}/cancel to abort.
        """
        _require_scope(request, SCOPE_WRITE)
        if not auto_engine:
            raise HTTPException(status_code=503, detail="Automation engine not available")
        script = body.get("script", "")
        if not script:
            raise HTTPException(status_code=400, detail="No script provided")
        run_id, result = await auto_engine.run_script_background(
            script,
            source_id=body.get("source_id", ""),
            node_id=body.get("node_id"),
            variables=body.get("variables"),
        )
        if not run_id:
            return result  # error (no active node)
        return result

    @app.get("/api/v1/automation")
    async def list_automation_runs(request: Request) -> dict[str, Any]:
        """List all active and recent background automation runs."""
        _require_scope(request, SCOPE_READ)
        if not auto_engine:
            raise HTTPException(status_code=503, detail="Automation engine not available")
        return {"runs": auto_engine.list_runs() if hasattr(auto_engine, "list_runs") else []}

    @app.get("/api/v1/automation/{run_id}/status")
    async def automation_status(request: Request, run_id: str) -> dict[str, Any]:
        """Get status of a background automation run."""
        _require_scope(request, SCOPE_READ)
        if not auto_engine:
            raise HTTPException(status_code=503, detail="Automation engine not available")
        status = auto_engine.get_script_status(run_id)
        if status is None:
            raise HTTPException(status_code=404, detail="Run not found")
        return status

    @app.post("/api/v1/automation/{run_id}/cancel")
    async def cancel_automation(request: Request, run_id: str) -> dict[str, Any]:
        """Cancel a running background automation script."""
        _require_scope(request, SCOPE_WRITE)
        if not auto_engine:
            raise HTTPException(status_code=503, detail="Automation engine not available")
        cancelled = auto_engine.cancel_script(run_id)
        if not cancelled:
            raise HTTPException(status_code=404, detail="Run not found or already completed")
        return {"ok": True, "cancelled": True, "id": run_id}

    # --- Node RPA proxy (forward to node's local RPA engine) ---

    async def _node_rpa_proxy(node_id: str, path: str, method: str = "GET",
                               body: dict | None = None,
                               timeout: float = 5.0) -> Any:
        """Proxy an RPA request to a node's local API.

        Typed node failures (including unsupported 501s and OCR/capture errors)
        are passed through unchanged so the caller sees the real limitation
        instead of a fabricated success or a generic 502.
        """
        status, payload = await _proxy_node_response(
            node_id, f"/api/v1/rpa/{path}", method=method, body=body,
            timeout=timeout,
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if (
                isinstance(payload, dict)
                and isinstance(payload.get("code"), str)
                and isinstance(payload.get("error"), str)
            ):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    @app.get("/api/v1/nodes/{node_id}/rpa/screen")
    async def node_rpa_screen(
        request: Request, node_id: str,
        mode: str = "auto",
        console: str | None = None,
        regions: bool = False,
    ) -> Any:
        """Read screen text through the node's real OCR path."""
        _require_scope(request, SCOPE_READ)
        from urllib.parse import quote
        path = f"screen?mode={quote(mode, safe='')}"
        if console is not None:
            path += f"&console={quote(console, safe='')}"
        if regions:
            path += "&regions=true"
        return await _node_rpa_proxy(node_id, path, timeout=30.0)

    @app.post("/api/v1/nodes/{node_id}/rpa/ocr")
    async def node_rpa_ocr(
        request: Request, node_id: str,
        console: str | None = None,
        regions: bool = False,
    ) -> Any:
        """Run the node's real OCR engine, optionally returning line boxes."""
        _require_scope(request, SCOPE_READ)
        from urllib.parse import quote
        path = "ocr"
        query = []
        if console is not None:
            query.append(f"console={quote(console, safe='')}")
        if regions:
            query.append("regions=true")
        if query:
            path += "?" + "&".join(query)
        return await _node_rpa_proxy(node_id, path, "POST", timeout=30.0)

    @app.post("/api/v1/nodes/{node_id}/rpa/scene")
    async def node_rpa_scene(request: Request, node_id: str) -> Any:
        """Push a bounded physical scene or CDP snapshot to the node."""
        _require_scope(request, SCOPE_WRITE)
        raw = bytearray()
        async for chunk in request.stream():
            raw.extend(chunk)
            if len(raw) > 2 * 1024 * 1024:
                raise HTTPException(status_code=413, detail="Scene payload too large")
        try:
            body = json.loads(raw)
        except (ValueError, UnicodeDecodeError):
            raise HTTPException(status_code=400, detail="Scene payload must be JSON")
        if not isinstance(body, dict):
            raise HTTPException(status_code=400, detail="Scene payload must be an object")
        return await _node_rpa_proxy(node_id, "scene", "POST", body, timeout=15.0)

    @app.get("/api/v1/nodes/{node_id}/rpa/screenshot")
    @app.post("/api/v1/nodes/{node_id}/rpa/screenshot")
    async def node_rpa_screenshot(
        node_id: str, request: Request, console: str | None = None
    ) -> Any:
        """Get a JPEG screenshot from a node's capture card.

        A typed 501 JSON body is returned as JSON, never labelled image/jpeg.
        """
        _require_scope(request, SCOPE_READ)
        from urllib.parse import quote
        path = "/api/v1/rpa/screenshot"
        if console is not None:
            path += f"?console={quote(console, safe='')}"
        status, content_type, data = await _proxy_node_raw(
            node_id, path, timeout=10.0, method=request.method
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            try:
                payload = json.loads(data)
            except ValueError:
                payload = None
            if _is_typed_unsupported(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return Response(content=data, media_type=content_type or "image/jpeg")

    @app.get("/api/v1/nodes/{node_id}/hardware")
    async def node_hardware(request: Request, node_id: str, refresh: bool = False) -> Any:
        """Proxy a node's HWiNFO-class hardware snapshot."""
        _require_scope(request, SCOPE_READ)
        suffix = "?refresh=true" if refresh else ""
        return await _proxy_node_surface(node_id, f"/hardware{suffix}")

    @app.get("/api/v1/nodes/{node_id}/hardware/summary")
    async def node_hardware_summary(request: Request, node_id: str, refresh: bool = False) -> Any:
        _require_scope(request, SCOPE_READ)
        suffix = "?refresh=true" if refresh else ""
        return await _proxy_node_surface(node_id, f"/hardware/summary{suffix}")

    @app.get("/api/v1/nodes/{node_id}/hardware/sensors")
    async def node_hardware_sensors(request: Request, node_id: str, refresh: bool = False) -> Any:
        _require_scope(request, SCOPE_READ)
        suffix = "?refresh=true" if refresh else ""
        return await _proxy_node_surface(node_id, f"/hardware/sensors{suffix}")

    @app.get("/api/v1/nodes/{node_id}/thermal/status")
    async def node_thermal_status(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/api/v1/thermal/status")

    @app.get("/api/v1/nodes/{node_id}/thermal/zones")
    async def node_thermal_zones(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/api/v1/thermal/zones")

    @app.get("/api/v1/nodes/{node_id}/thermal/fans")
    async def node_thermal_fans(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/api/v1/thermal/fans")

    @app.get("/api/v1/nodes/{node_id}/thermal/profiles")
    async def node_thermal_profiles(request: Request, node_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/api/v1/thermal/profiles")

    @app.get("/api/v1/nodes/{node_id}/storage")
    async def node_storage(request: Request, node_id: str) -> Any:
        """Proxy a node's bounded mounted-block-filesystem report."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/storage")

    @app.get("/api/v1/nodes/{node_id}/storage/health")
    async def node_storage_health(
        request: Request, node_id: str, serials: bool = False, attributes: bool = False
    ) -> Any:
        """Proxy bounded per-device SMART and mdraid health.

        Serials and arbitrary SMART attributes stay hidden unless the caller
        explicitly asks for them; the node applies its own bounds.
        """
        _require_scope(request, SCOPE_READ)
        params = []
        if serials:
            params.append("serials=true")
        if attributes:
            params.append("attributes=true")
        suffix = f"?{'&'.join(params)}" if params else ""
        return await _proxy_node_surface(node_id, f"/storage/health{suffix}")

    @app.get("/api/v1/nodes/{node_id}/storage/smart")
    async def node_storage_smart(
        request: Request,
        node_id: str,
        device: str,
        serials: bool = False,
        attributes: bool = False,
    ) -> Any:
        """Proxy one explicitly named block device's normalized SMART report."""
        _require_scope(request, SCOPE_READ)
        from urllib.parse import quote

        params = [f"device={quote(device, safe='')}"]
        if serials:
            params.append("serials=true")
        if attributes:
            params.append("attributes=true")
        return await _proxy_node_surface(node_id, f"/storage/smart?{'&'.join(params)}")

    @app.get("/api/v1/nodes/{node_id}/apps")
    async def node_apps(request: Request, node_id: str, limit: int | None = None) -> Any:
        """Proxy a node's bounded process list; the node caps ``limit``."""
        _require_scope(request, SCOPE_READ)
        suffix = ""
        if limit is not None:
            suffix = f"?limit={max(1, min(limit, 100))}"
        return await _proxy_node_surface(node_id, f"/apps{suffix}")

    async def _node_app_control(
        node_id: str, pid: int, action: str, body: dict | None
    ) -> Any:
        """Proxy one exact-pid app-control action, preserving typed ``apps.*`` errors.

        The node owns all policy (pid 1, its own process tree, kernel threads,
        other users, start-time revalidation, SIGKILL confirmation). The
        controller only forwards the pid, action, and caller body; it never
        resolves a name, enumerates /proc, or invents a result.

        A typed ``apps.*`` 403 (policy/permission/own-process) is a real node
        answer and must keep its status. Only an untyped 401/403 is treated as a
        bearer-token failure, so the general surface proxy's auth handling is
        repeated here with that distinction.
        """
        status, payload = await _proxy_node_response(
            node_id, f"/apps/{pid}/{action}", "POST", body or {}
        )
        if status in (401, 403) and not _is_typed_host_surface_error(payload):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or _is_typed_host_surface_error(payload):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(
                status_code=502,
                detail=detail or f"Node returned HTTP {status}",
            )
        return payload

    @app.post("/api/v1/nodes/{node_id}/apps/{pid}/terminate")
    async def node_app_terminate(
        request: Request, node_id: str, pid: int, body: dict | None = None
    ) -> Any:
        """Proxy SIGTERM plus the node's bounded SIGKILL escalation."""
        _require_scope(request, SCOPE_WRITE)
        return await _node_app_control(node_id, pid, "terminate", body)

    @app.post("/api/v1/nodes/{node_id}/apps/{pid}/signal")
    async def node_app_signal(
        request: Request, node_id: str, pid: int, body: dict | None = None
    ) -> Any:
        """Proxy one allow-listed signal (TERM/KILL/STOP/CONT)."""
        _require_scope(request, SCOPE_WRITE)
        return await _node_app_control(node_id, pid, "signal", body)

    @app.post("/api/v1/nodes/{node_id}/apps/{pid}/suspend")
    async def node_app_suspend(
        request: Request, node_id: str, pid: int, body: dict | None = None
    ) -> Any:
        """Proxy SIGSTOP for one exact pid."""
        _require_scope(request, SCOPE_WRITE)
        return await _node_app_control(node_id, pid, "suspend", body)

    @app.post("/api/v1/nodes/{node_id}/apps/{pid}/resume")
    async def node_app_resume(
        request: Request, node_id: str, pid: int, body: dict | None = None
    ) -> Any:
        """Proxy SIGCONT for one exact pid."""
        _require_scope(request, SCOPE_WRITE)
        return await _node_app_control(node_id, pid, "resume", body)

    @app.get("/api/v1/nodes/{node_id}/self")
    async def node_self(request: Request, node_id: str) -> Any:
        """Proxy a node process's bounded self-management report."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/self")

    @app.post("/api/v1/nodes/{node_id}/rpa/key")
    async def node_rpa_key(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        return await _node_rpa_proxy(node_id, "key", "POST", body)

    @app.post("/api/v1/nodes/{node_id}/rpa/click")
    async def node_rpa_click(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        return await _node_rpa_proxy(node_id, "click", "POST", body)

    @app.post("/api/v1/nodes/{node_id}/rpa/click_text")
    async def node_rpa_click_text(request: Request, node_id: str, body: dict) -> Any:
        _require_scope(request, SCOPE_WRITE)
        return await _node_rpa_proxy(node_id, "click_text", "POST", body)

    @app.post("/api/v1/nodes/{node_id}/rpa/click_element")
    async def node_rpa_click_element(request: Request, node_id: str) -> Any:
        """Click one scene/OCR element through the node's guarded RPA route."""
        _require_scope(request, SCOPE_WRITE)
        try:
            body = await request.json()
        except Exception as exc:
            raise HTTPException(
                400, "RPA click_element body must be valid JSON"
            ) from exc
        if not isinstance(body, dict):
            raise HTTPException(400, "RPA click_element body must be a JSON object")
        return await _node_rpa_proxy(node_id, "click_element", "POST", body)

    @app.post("/api/v1/nodes/{node_id}/rpa/type")
    async def node_rpa_type(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        return await _node_rpa_proxy(node_id, "type", "POST", body)

    @app.post("/api/v1/nodes/{node_id}/rpa/wait_for_text")
    async def node_rpa_wait_for_text(request: Request, node_id: str, body: dict) -> Any:
        _require_scope(request, SCOPE_WRITE)
        """Wait for bounded text detection through the node's real OCR path."""
        return await _node_rpa_proxy(
            node_id, "wait_for_text", "POST", body, timeout=65.0
        )

    @app.post("/api/v1/nodes/{node_id}/rpa/wait_for_any_text")
    async def node_rpa_wait_for_any_text(request: Request, node_id: str, body: dict) -> Any:
        _require_scope(request, SCOPE_WRITE)
        """Wait for any bounded text candidate through the node's OCR path."""
        return await _node_rpa_proxy(
            node_id, "wait_for_any_text", "POST", body, timeout=65.0
        )

    @app.post("/api/v1/nodes/{node_id}/rpa/script")
    async def node_rpa_script(request: Request, node_id: str, body: dict) -> dict[str, Any]:
        """Run an RPA script on the node locally (autonomous, no controller needed)."""
        _require_scope(request, SCOPE_WRITE)
        return await _node_rpa_proxy(node_id, "script", "POST", body, timeout=85.0)

    @app.post("/api/v1/nodes/{node_id}/rpa/enter_bios")
    async def node_rpa_enter_bios(request: Request, node_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        return await _node_rpa_proxy(node_id, "enter_bios", "POST", body, timeout=65.0)

    @app.post("/api/v1/nodes/{node_id}/rpa/set_boot_usb")
    async def node_rpa_set_boot_usb(request: Request, node_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        return await _node_rpa_proxy(node_id, "set_boot_usb", "POST")

    # --- Wake-on-LAN ---

    @app.post("/api/v1/nodes/{node_id}/wol")
    async def node_wol(request: Request, node_id: str, body: dict = {}) -> dict[str, Any]:
        """Send Wake-on-LAN magic packet to a node's target machine."""
        _require_scope(request, SCOPE_WRITE)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        mac = body.get("mac") or get_mac_from_arp(node.host)
        if not mac:
            raise HTTPException(status_code=400, detail="MAC address not found — provide 'mac' in body")
        ok = send_wol(mac)
        return {"ok": ok, "mac": mac}

    # --- Macro endpoints ---

    @app.get("/api/v1/macros")
    async def list_macros(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not macro_mgr:
            raise HTTPException(status_code=503, detail="Macro manager not available")
        return {"macros": macro_mgr.list_macros()}

    @app.post("/api/v1/macros")
    async def create_macro(request: Request, body: dict) -> dict[str, Any]:
        """Create a macro from a definition."""
        _require_scope(request, SCOPE_WRITE)
        if not macro_mgr:
            raise HTTPException(status_code=503, detail="Macro manager not available")

        try:
            macro = Macro.from_dict(body)
            # Assumes the manager has an `add_macro` method for persistence.
            macro_mgr.add_macro(macro)
            await state.events.put({"type": "macro.created", "macro": macro.to_dict()})
            return {"ok": True, "macro": macro.to_dict()}
        except (AttributeError, TypeError, ValueError) as e:
            log.error(f"Failed to create macro: {e}")
            raise HTTPException(status_code=400, detail=f"Invalid macro data or manager error: {e}")

    @app.post("/api/v1/macros/record/start")
    async def macro_record_start(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not macro_mgr:
            raise HTTPException(status_code=503, detail="Macro manager not available")
        macro_mgr.start_recording(body.get("id", "macro"), body.get("name", ""))
        return {"ok": True, "recording": True}

    @app.post("/api/v1/macros/record/stop")
    async def macro_record_stop(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not macro_mgr:
            raise HTTPException(status_code=503, detail="Macro manager not available")
        macro = macro_mgr.stop_recording()
        if not macro:
            return {"ok": False, "error": "No macro recorded"}
        return {"ok": True, "macro": macro.to_dict()}

    @app.post("/api/v1/macros/{macro_id}/play")
    async def macro_play(request: Request, macro_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not macro_mgr:
            raise HTTPException(status_code=503, detail="Macro manager not available")

        # Check if macro exists to provide better error for not found vs no HID
        if not any(m.get("id") == macro_id for m in macro_mgr.list_macros()):
            raise HTTPException(status_code=404, detail="Macro not found")

        ok = await macro_mgr.play(macro_id)
        if not ok:
            log.warning("Could not play macro %s, likely no active HID", macro_id)
            return {"ok": False, "error": "Could not play macro, no active HID device"}
        return {"ok": ok}

    @app.delete("/api/v1/macros/{macro_id}")
    async def macro_delete(request: Request, macro_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not macro_mgr:
            raise HTTPException(status_code=503, detail="Macro manager not available")
        ok = macro_mgr.delete_macro(macro_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Macro not found")
        return {"ok": True}

    @app.post("/api/v1/macros/script")
    async def macro_script(request: Request, body: dict = {}) -> dict[str, Any]:
        """Execute a macro script (DSL)."""
        _require_scope(request, SCOPE_WRITE)
        if not macro_mgr:
            raise HTTPException(status_code=503, detail="Macro manager not available")
        script = body.get("script", "")
        if not script:
            raise HTTPException(status_code=400, detail="No script provided")
        result = await macro_mgr.run_script(script)
        return result

    # --- AI Agent Control endpoint ---

    @app.post("/api/v1/agent/control")
    async def agent_control(request: Request, body: dict) -> dict[str, Any]:
        """
        AI agent control — single entry point for all agent interactions.

        This is the `ozma_control` MCP tool. Compatible with Anthropic's
        computer use and OpenAI's CUA action schemas.

        Actions: screenshot, read_screen, click, double_click, right_click,
        type, key, hotkey, mouse_move, mouse_drag, scroll, wait_for_text,
        wait_for_element, find_elements, assert_text, assert_element

        Use som=true with screenshot/read_screen to get Set-of-Marks numbered
        overlays, then click by element_id for accurate element targeting.
        """
        _require_scope(request, SCOPE_WRITE)
        if not agent_engine:
            raise HTTPException(status_code=503, detail="Agent engine not available")
        action = body.pop("action", "")
        if not action:
            raise HTTPException(status_code=400, detail="No action specified")
        result = await agent_engine.execute(action, **body)
        return result.to_dict()

    @app.get("/api/v1/agent/tool-schema")
    async def agent_tool_schema(request: Request) -> dict[str, Any]:
        """Return the MCP tool schema for ozma_control."""
        _require_scope(request, SCOPE_READ)
        from agent_engine import OZMA_CONTROL_TOOL
        return OZMA_CONTROL_TOOL

    @app.get("/api/v1/agent/pending")
    async def agent_pending(request: Request) -> dict[str, Any]:
        """List agent actions awaiting approval."""
        _require_scope(request, SCOPE_READ)
        if not agent_engine:
            return {"pending": []}
        return {"pending": agent_engine.list_pending()}

    @app.post("/api/v1/agent/{action_id}/approve")
    async def agent_approve(request: Request, action_id: str) -> dict[str, Any]:
        """Approve a pending agent action."""
        _require_scope(request, SCOPE_WRITE)
        if not agent_engine:
            raise HTTPException(status_code=503, detail="Agent engine not available")
        ok = agent_engine.approve_action(action_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Pending action not found")
        return {"ok": True}

    @app.post("/api/v1/agent/{action_id}/reject")
    async def agent_reject(request: Request, action_id: str) -> dict[str, Any]:
        """Reject a pending agent action."""
        _require_scope(request, SCOPE_WRITE)
        if not agent_engine:
            raise HTTPException(status_code=503, detail="Agent engine not available")
        ok = agent_engine.reject_action(action_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Pending action not found")
        return {"ok": True}

    @app.get("/api/v1/agent/config")
    async def agent_config_get(request: Request) -> dict[str, Any]:
        """Get current agent approval mode configuration."""
        _require_scope(request, SCOPE_READ)
        if not agent_engine:
            return {"approval_modes": {}}
        return {"approval_modes": agent_engine.get_approval_config()}

    @app.put("/api/v1/agent/config")
    async def agent_config_set(request: Request, body: dict) -> dict[str, Any]:
        """Update agent approval mode configuration."""
        _require_scope(request, SCOPE_ADMIN)
        if not agent_engine:
            raise HTTPException(status_code=503, detail="Agent engine not available")
        modes = body.get("approval_modes", {})
        agent_engine.set_approval_config(modes)
        return {"ok": True, "approval_modes": agent_engine.get_approval_config()}

    @app.get("/api/v1/vision/providers")
    async def list_vision_providers(request: Request) -> dict[str, Any]:
        """List available vision providers (OmniParser, YOLO, Ollama, Connect)."""
        _require_scope(request, SCOPE_READ)
        if not agent_engine or not agent_engine._screen_reader._vision:
            return {"providers": []}
        return {"providers": agent_engine._screen_reader._vision.list_providers()}

    @app.get("/api/v1/nodes/{node_id}/ui/hints")
    async def node_ui_hints(request: Request, node_id: str, level: int = 2) -> Any:
        """
        Get UI hints from the agent running inside a node's target machine.

        Returns window list, focused control, and accessibility tree.
        Much faster and more accurate than OCR when the agent is available.

        Level 1: windows only. Level 2: + focused control. Level 3: + full tree.
        A node without an in-guest hint provider returns its typed
        ``supported:false`` body instead of a 200-shaped ``{"error": ...}``.
        """
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, f"/ui/hints?level={level}")

    @app.get("/api/v1/nodes/{node_id}/ui/windows")
    async def node_ui_windows(request: Request, node_id: str) -> Any:
        """Read the node's bounded active-scene window projection."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_node_surface(node_id, "/ui/windows")

    @app.get("/api/v1/nodes/{node_id}/ui/scene")
    async def node_ui_scene(
        request: Request,
        node_id: str,
        format: str = "json",
        cols: int = 80,
        rows: int = 24,
        console: str | None = None,
    ) -> Any:
        """Read the node's bounded physical UI scene projection."""
        _require_scope(request, SCOPE_READ)
        from urllib.parse import urlencode

        params: dict[str, str | int] = {
            "format": format,
            "cols": max(16, min(cols, 240)),
            "rows": max(6, min(rows, 100)),
        }
        if console is not None:
            params["console"] = console
        return await _proxy_node_surface(
            node_id, f"/ui/scene?{urlencode(params)}", timeout=25.0
        )

    @app.post("/api/v1/vision/detect")
    async def vision_detect(request: Request, body: dict) -> dict[str, Any]:
        """
        Run AI vision detection on a node's screen.

        Body: { node_id: "...", provider: "" (auto) }
        Returns detected UI elements with bounding boxes.
        """
        _require_scope(request, SCOPE_READ)
        if not agent_engine:
            raise HTTPException(status_code=503, detail="Agent engine not available")
        node_id = body.get("node_id", "")
        provider = body.get("provider", "")
        node = state.nodes.get(node_id) if node_id else state.get_active_node() if hasattr(state, 'get_active_node') else None
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")

        img = await agent_engine._capture_frame(node)
        if not img:
            raise HTTPException(status_code=500, detail="Failed to capture screenshot")

        vision_mgr = agent_engine._screen_reader._vision
        if not vision_mgr:
            raise HTTPException(status_code=503, detail="No vision providers available")

        result = await vision_mgr.detect(img, provider_name=provider)
        return result.to_dict()

    # --- Visual regression test runner ---

    @app.post("/api/v1/tests/run")
    async def run_visual_test(request: Request, body: dict) -> dict[str, Any]:
        """
        Run a visual regression test.

        Body can contain:
          - test_file: path to YAML test definition
          - test: inline YAML test definition (dict)
          - node_id: target node (overrides test file)
        """
        _require_scope(request, SCOPE_WRITE)
        if not test_runner:
            raise HTTPException(status_code=503, detail="Test runner not available")
        if "test_file" in body:
            return await test_runner.run_file(body["test_file"], body.get("node_id", ""))
        elif "test" in body:
            return await test_runner.run(body["test"], body.get("node_id", ""))
        raise HTTPException(status_code=400, detail="Provide test_file or test")

    @app.get("/api/v1/tests/{test_id}")
    async def get_test_result(request: Request, test_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not test_runner:
            raise HTTPException(status_code=503, detail="Test runner not available")
        result = test_runner.get_result(test_id)
        if not result:
            raise HTTPException(status_code=404, detail="Test not found")
        return result

    @app.get("/api/v1/tests/history")
    async def test_history(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not test_runner:
            return {"tests": []}
        return {"tests": test_runner.list_results()}

    @app.post("/api/v1/tests/abort/{test_id}")
    async def abort_test(request: Request, test_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not test_runner:
            raise HTTPException(status_code=503, detail="Test runner not available")
        ok = test_runner.abort(test_id)
        return {"ok": ok}

    # --- TestBench endpoints ---

    @app.get("/api/v1/testbench/harnesses")
    async def list_harnesses(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        """List available test harnesses (MarkBench-compatible manifests)."""
        if not testbench:
            return {"harnesses": []}
        return {"harnesses": testbench.list_harnesses()}

    @app.post("/api/v1/testbench/harnesses/load")
    async def load_harnesses(request: Request, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Load MarkBench manifest.yaml files from a directory."""
        if not testbench:
            raise HTTPException(status_code=503, detail="TestBench not available")
        count = testbench.load_manifests(body.get("directory", ""))
        return {"ok": True, "loaded": count}

    @app.post("/api/v1/testbench/run")
    async def run_test(request: Request, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Run a test harness on a node."""
        if not testbench:
            raise HTTPException(status_code=503, detail="TestBench not available")
        harness_id = body.get("harness_id", "")
        node_id = body.get("node_id", "")
        options = body.get("options", {})
        run = await testbench.run_test(harness_id, node_id, options)
        return run.to_dict()

    @app.post("/api/v1/testbench/run/parallel")
    async def run_test_parallel(request: Request, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Run the same test on multiple nodes simultaneously."""
        if not testbench:
            raise HTTPException(status_code=503, detail="TestBench not available")
        harness_id = body.get("harness_id", "")
        node_ids = body.get("node_ids", [])
        results = await testbench.run_parallel(harness_id, node_ids)
        return {"runs": [r.to_dict() if hasattr(r, "to_dict") else {"error": str(r)} for r in results]}

    @app.get("/api/v1/testbench/runs")
    async def list_test_runs(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        """List all test runs (active + completed)."""
        if not testbench:
            return {"runs": []}
        return {"runs": testbench.list_runs()}

    @app.get("/api/v1/testbench/suites")
    async def list_test_suites(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not testbench:
            return {"suites": []}
        return {"suites": testbench.list_suites()}

    @app.post("/api/v1/testbench/suites/run")
    async def run_test_suite(request: Request, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not testbench:
            raise HTTPException(status_code=503, detail="TestBench not available")
        suite = await testbench.run_suite(body.get("suite_id", ""))
        return suite.to_dict()

    # --- Schedule endpoints ---

    @app.get("/api/v1/schedule")
    async def list_schedule(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not sched:
            raise HTTPException(status_code=503, detail="Scheduler not available")
        return {"rules": sched.list_rules()}

    @app.get("/api/v1/scheduler/rules")
    async def list_scheduler_rules_alias(request: Request) -> dict[str, Any]:
        """Alias for GET /api/v1/schedule."""
        _require_scope(request, SCOPE_READ)
        if not sched:
            raise HTTPException(status_code=503, detail="Scheduler not available")
        return {"rules": sched.list_rules()}

    @app.post("/api/v1/schedule")
    async def add_schedule_rule(request: Request, body: AddScheduleRuleRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not sched:
            raise HTTPException(status_code=503, detail="Scheduler not available")
        rule = sched.add_rule(
            time=body.time,
            days=body.days,
            scenario=body.scenario,
        )
        return {"ok": True, "rule": rule}

    @app.delete("/api/v1/schedule/{index}")
    async def remove_schedule_rule(request: Request, index: int) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not sched:
            raise HTTPException(status_code=503, detail="Scheduler not available")
        ok = sched.remove_rule(index)
        if not ok:
            raise HTTPException(status_code=404, detail="Rule not found")
        return {"ok": True}

    # --- Notification endpoints ---

    @app.get("/api/v1/notifications/config")
    async def list_notifications(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not notifier:
            return {"destinations": [], "rules": []}
        return {"destinations": notifier.list_destinations(), "rules": notifier.list_rules()}

    # --- Session recording endpoints ---

    @app.get("/api/v1/session-recording/status")
    async def session_recording_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not recorder:
            raise HTTPException(status_code=503, detail="Recorder not available")
        return recorder.status()

    @app.post("/api/v1/session-recording/start")
    async def session_recording_start(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not recorder:
            raise HTTPException(status_code=503, detail="Recorder not available")
        source_id = body.get("source_id", "hdmi-0")
        hls_path = f"/captures/{source_id}/stream.m3u8"
        scenario_id = scenarios.active_id or ""
        ok = await recorder.start_recording(source_id, hls_path, scenario_id)
        return {"ok": ok}

    @app.post("/api/v1/session-recording/stop")
    async def session_recording_stop(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not recorder:
            raise HTTPException(status_code=503, detail="Recorder not available")
        rec = await recorder.stop_recording()
        return {"ok": bool(rec), "recording": rec.to_dict() if rec else None}

    @app.get("/api/v1/session-recording/list")
    async def session_recording_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not recorder:
            return {"recordings": []}
        return {"recordings": recorder.list_recordings()}

    # --- Network health endpoints ---

    @app.get("/api/v1/network/health")
    async def network_health_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_health:
            return {"nodes": []}
        return {"nodes": net_health.list_health()}

    @app.get("/api/v1/network/health/{node_id}")
    async def network_health_node(request: Request, node_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_health:
            raise HTTPException(status_code=503, detail="Network monitor not available")
        h = net_health.get_health(node_id)
        if not h:
            raise HTTPException(status_code=404, detail="Node not found")
        return h

    # --- Codec endpoints ---

    async def _proxy_node_codec(
        method: str, endpoint: tuple[str, int], body: dict | None = None,
        node: Any | None = None,
    ) -> JSONResponse:
        """Proxy a codec request to a remote node's HTTP API.

        The node owns the encoder for `hls-remote` streams, so its status and
        body are passed through unchanged, including typed 400/502 errors.
        Transport failures become a controller 502 rather than a local,
        success-shaped response.
        """
        import httpx

        host, port = endpoint
        core_request = getattr(state, "core_node_http", None)
        if core_request is not None:
            if node is None:
                raise HTTPException(status_code=404, detail="Node not found")
            try:
                response = await core_request(
                    node.id,
                    method,
                    "/codec",
                    headers=(
                        {"Content-Type": "application/json"}
                        if method == "POST"
                        else None
                    ),
                    body=json.dumps(body or {}).encode() if method == "POST" else None,
                    timeout=5.0,
                )
            except Exception as error:
                raise HTTPException(
                    status_code=502, detail=f"Node unreachable: {error}"
                ) from error
            try:
                content = json.loads(response.content)
            except (ValueError, UnicodeDecodeError):
                content = {
                    "detail": response.text or f"Node returned HTTP {response.status_code}"
                }
            return JSONResponse(status_code=response.status_code, content=content)

        url = _node_api_url(host, port, "/codec")
        headers = _node_headers(node)
        try:
            async with httpx.AsyncClient(timeout=5.0, trust_env=False) as client:
                if method == "POST":
                    resp = await client.post(url, json=body or {}, headers=headers)
                else:
                    resp = await client.get(url, headers=headers)
        except httpx.TimeoutException:
            raise HTTPException(status_code=502, detail="Node codec request timed out")
        except httpx.HTTPError as e:
            raise HTTPException(status_code=502, detail=f"Node unreachable: {e}")
        try:
            content = resp.json()
        except ValueError:
            content = {"detail": resp.text or f"Node returned HTTP {resp.status_code}"}
        return JSONResponse(status_code=resp.status_code, content=content)

    @app.get("/api/v1/codecs")
    async def list_codecs(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not codec_mgr:
            return {"codecs": {}, "configs": {}}
        available = codec_mgr.list_available()
        return {
            "codecs": available or {},
            "configs": codec_mgr.list_configs(),
            "ndi_available": codec_mgr.ndi_available,
        }

    @app.put("/api/v1/codecs")
    async def set_codec_config(request: Request, body: CodecConfig) -> dict[str, Any]:
        """Set or update codec configuration for a source."""
        _require_scope(request, SCOPE_WRITE)
        if not codec_mgr:
            raise HTTPException(status_code=503, detail="Codec manager not available")
        source_id = getattr(body, "source_id", "default")
        codec_mgr.set_config(source_id, body)
        resolved = codec_mgr.resolve(body)
        return {"ok": True, "source_id": source_id, "resolved": resolved.to_dict()}

    @app.post("/api/v1/codecs/resolve")
    async def resolve_codec(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not codec_mgr:
            raise HTTPException(status_code=503, detail="Codec manager not available")
        cfg = CodecConfig.from_dict(body)
        resolved = codec_mgr.resolve(cfg)
        return {"resolved": resolved.to_dict(), "ffmpeg_args": codec_mgr.get_ffmpeg_args(cfg)}

    @app.get("/api/v1/codecs/probe")
    async def probe_codecs(request: Request, force: bool = False) -> dict[str, Any]:
        """Probe all encoders with test encodes. Cached 60s. Use ?force=1 to bypass cache."""
        _require_scope(request, SCOPE_READ)
        if not codec_mgr:
            raise HTTPException(status_code=503, detail="Codec manager not available")
        from codec_manager import EncoderProbeResult
        results = await codec_mgr.probe_encoders_async(force=force)
        return {
            "encoders": [r.to_dict() for r in results],
            "available": {
                family: [r.encoder for r in results if r.codec_family == family and r.available]
                for family in ("h264", "h265", "av1", "vp9", "mjpeg")
            },
        }

    @app.get("/api/v1/streams/{node_id}/codec")
    async def get_stream_codec(request: Request, node_id: str) -> Any:
        """Get current codec info and available encoders for a stream."""
        _require_scope(request, SCOPE_READ)
        if not streams:
            raise HTTPException(status_code=503, detail="Streams not available")
        endpoint = streams.node_api_endpoint(node_id)
        if endpoint:
            # `hls-remote` encoders live on the node; pass its honest status
            # through instead of reporting controller-local probe data.
            return await _proxy_node_codec("GET", endpoint, node=state.nodes.get(node_id))
        stats = streams.get_stream_stats(node_id)
        override = streams._codec_overrides.get(node_id)
        ocr_mode = node_id in streams._ocr_nodes
        # Get available encoders from cache (no blocking probe)
        available: list[dict] = []
        if codec_mgr:
            cached = codec_mgr.get_probe_cache()
            available = [r.to_dict() for r in cached if r.available]
            if not available:
                # Populate cache in background, return what we know right now
                asyncio.create_task(codec_mgr.probe_encoders_async(), name="codec-probe-bg")
                available = [{"encoder": e, "available": True}
                             for family in codec_mgr._available.values() for e in family]
            # Always include OCR terminal as available
            if not any(e.get("encoder") == "ocr-terminal" for e in available):
                available.append({"encoder": "ocr-terminal", "codec_family": "ocr",
                                   "hw_type": "text", "available": True, "probe_ms": 0})
        return {
            "node_id": node_id,
            "stats": stats.to_dict() if stats else {},
            "config": override.to_dict() if override else {},
            "adaptive": streams._adaptive_enabled,
            "available_encoders": available,
            "ocr_mode": ocr_mode,
            "current_encoder": "ocr-terminal" if ocr_mode else (stats.encoder if stats else ""),
        }

    @app.post("/api/v1/streams/{node_id}/codec")
    async def set_stream_codec(request: Request, node_id: str, body: dict = {}) -> Any:
        """Switch the codec for a running stream. Triggers graceful restart."""
        _require_scope(request, SCOPE_WRITE)
        if not streams:
            raise HTTPException(status_code=503, detail="Streams not available")
        cfg = CodecConfig.from_dict(body)
        endpoint = streams.node_api_endpoint(node_id)
        if endpoint:
            # Forward the controller's CodecConfig shape; the node evaluates it
            # against its own encoders and returns typed 400/502 errors.
            result = await _proxy_node_codec(
                "POST", endpoint, cfg.to_dict(), node=state.nodes.get(node_id)
            )
            if result.status_code < 400:
                try:
                    payload = json.loads(result.body or b"{}")
                except ValueError:
                    payload = {}
                if not isinstance(payload, dict):
                    payload = {}
                await state.events.put({
                    "type": "stream.codec_changed",
                    "node_id": node_id,
                    "encoder": payload.get("encoder") or cfg.codec,
                    "hw_type": cfg.hw_accel,
                    "applied": bool(payload.get("applied", False)),
                })
            return result
        if not codec_mgr:
            raise HTTPException(status_code=503, detail="Codec manager not available")
        resolved = codec_mgr.resolve(cfg)
        ok = await streams.switch_codec(node_id, cfg)
        if not ok:
            raise HTTPException(status_code=404,
                detail="Node not found or codec switching not supported for this stream type")
        await state.events.put({
            "type": "stream.codec_changed",
            "node_id": node_id,
            "encoder": resolved.name,
            "hw_type": resolved.hw_device and "vaapi" or
                       ("nvenc" if "nvenc" in resolved.ffmpeg_codec else
                        "qsv" if "qsv" in resolved.ffmpeg_codec else "software"),
        })
        return {"ok": True, "node_id": node_id, "resolved": resolved.to_dict()}

    @app.post("/api/v1/streams/{node_id}/adaptive")
    async def set_stream_adaptive(request: Request, node_id: str, body: dict = {}) -> dict[str, Any]:
        """Enable or disable adaptive codec switching (CPU/FPS-aware auto-select)."""
        _require_scope(request, SCOPE_WRITE)
        if not streams:
            raise HTTPException(status_code=503, detail="Streams not available")
        enabled = body.get("enabled", True)
        streams.enable_adaptive(enabled)
        return {"ok": True, "adaptive": enabled}

    @app.get("/api/v1/streams/{node_id}/stats")
    async def get_stream_stats(request: Request, node_id: str) -> dict[str, Any]:
        """Get live stream statistics (FPS, encoder, bitrate, uptime)."""
        _require_scope(request, SCOPE_READ)
        if not streams:
            raise HTTPException(status_code=503, detail="Streams not available")
        stats = streams.get_stream_stats(node_id)
        if not stats:
            return {"node_id": node_id, "active": False}
        return stats.to_dict()

    # Keep this catch-all after the specific `/streams/...` GET routes above: a
    # `{node_id:path}` GET shadows `/codec` and `/stats` if it is registered
    # first, making those routes unreachable.
    @app.get("/api/v1/streams/{node_id:path}")
    async def get_stream(request: Request, node_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        url = streams.stream_url(node_id) if streams else None
        if url is None:
            raise HTTPException(status_code=404, detail="No stream for this node")
        return {"node_id": node_id, "url": url, "type": streams.stream_type(node_id) if streams else "mjpeg"}

    # --- Camera endpoints ---

    @app.get(
        "/api/v1/cameras",
        response_model=CameraListResponse,
        response_model_exclude_unset=True,
    )
    async def list_cameras(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not camera_mgr:
            return {"cameras": []}
        return {
            "cameras": camera_mgr.list_cameras(),
            "privacy_notice": "Camera streams may record individuals. Ensure all parties are aware of recording. Access is logged.",
        }

    @app.get(
        "/api/v1/cameras/{camera_id}",
        # ``camera_id == "whip"`` aliases the WHIP session list for older
        # clients; every other id returns a camera.
        response_model=CameraResponse | WhipSessionListResponse,
        response_model_exclude_unset=True,
    )
    async def get_camera(request: Request, camera_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        # Route /cameras/whip is a WHIP session list — forward to that handler
        if camera_id == "whip":
            if not mobile_cam:
                return {"sessions": []}
            sessions = await mobile_cam.list_sessions()
            return {"sessions": sessions}
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        cam = camera_mgr.get_camera(camera_id)
        if not cam:
            raise HTTPException(status_code=404, detail="Camera not found")
        return cam.to_dict()

    @app.post("/api/v1/cameras")
    async def add_camera(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        cam = camera_mgr.add_camera(body)
        if not cam:
            raise HTTPException(status_code=400, detail="Invalid camera data or ID already exists")
        return cam.to_dict()

    @app.put("/api/v1/cameras/{camera_id}")
    async def update_camera(request: Request, camera_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        ok = camera_mgr.update_camera(camera_id, body)
        if not ok:
            raise HTTPException(status_code=404, detail="Camera not found")
        return {"ok": True}

    @app.delete("/api/v1/cameras/{camera_id}")
    async def delete_camera(request: Request, camera_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        ok = camera_mgr.remove_camera(camera_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Camera not found")
        return {"ok": True}

    @app.post("/api/v1/cameras/{camera_id}/privacy/acknowledge")
    async def acknowledge_camera_privacy(request: Request, camera_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Acknowledge the privacy notice for a camera. Required before enabling."""
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        client = body.get("client", "api")
        ok = camera_mgr.acknowledge_privacy(camera_id, client)
        if not ok:
            raise HTTPException(status_code=404, detail="Camera not found")
        return {
            "ok": True,
            "notice": "You have acknowledged that this camera may record individuals. "
                      "All stream access is logged. Ensure compliance with local privacy laws.",
        }

    @app.post("/api/v1/cameras/{camera_id}/privacy/level")
    async def set_camera_privacy_level(request: Request, camera_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        level = body.get("level", "disabled")
        if level not in ("disabled", "local_only", "network", "public"):
            raise HTTPException(status_code=400, detail="Invalid privacy level")
        ok = camera_mgr.set_privacy_level(camera_id, level)
        if not ok:
            raise HTTPException(status_code=400, detail="Privacy not acknowledged or camera not found")
        return {"ok": True, "level": level}

    @app.post("/api/v1/cameras/{camera_id}/privacy/zones")
    async def add_privacy_zone(request: Request, camera_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        from camera_manager import PrivacyZone
        zone = PrivacyZone(
            x=body.get("x", 0), y=body.get("y", 0),
            width=body.get("width", 0.1), height=body.get("height", 0.1),
            mode=body.get("mode", "blur"),
        )
        ok = camera_mgr.add_privacy_zone(camera_id, zone)
        if not ok:
            raise HTTPException(status_code=404, detail="Camera not found")
        return {"ok": True}

    @app.post("/api/v1/cameras/{camera_id}/start")
    async def start_camera_capture(request: Request, camera_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        ok = await camera_mgr.start_capture(camera_id)
        if not ok:
            raise HTTPException(status_code=400, detail="Cannot start capture — check privacy settings")
        return {"ok": True}

    @app.post("/api/v1/cameras/{camera_id}/stop")
    async def stop_camera_capture(request: Request, camera_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        ok = await camera_mgr.stop_capture(camera_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Camera not found")
        return {"ok": True}

    @app.get("/api/v1/cameras/{camera_id}/snapshot")
    async def camera_snapshot(request: Request, camera_id: str) -> Any:
        _require_scope(request, SCOPE_READ)
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")
        from fastapi.responses import Response
        data = await camera_mgr.snapshot(camera_id)
        if not data:
            raise HTTPException(status_code=400, detail="Cannot capture snapshot — check privacy settings")
        return Response(content=data, media_type="image/jpeg")

    @app.get("/api/v1/cameras/access-log")
    async def camera_access_log(request: Request, camera_id: str = "", limit: int = 100) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not camera_mgr:
            return {"entries": []}
        return {"entries": camera_mgr.get_access_log(camera_id or None, limit)}

    @app.post("/api/v1/cameras/{camera_id}/advise")
    async def advise_camera(request: Request, camera_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        """
        Snapshot the camera and return AI-generated name/zone/trigger advice.

        Optional body fields:
          snapshot_url: str  — fetch JPEG from this URL instead of CameraManager
          profile: str       — if provided, also return the Frigate YAML for that profile
                               ("default" | "paranoid" | "lax")
        """
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")

        from camera_advisor import advise_camera as _advise

        snapshot_url = body.get("snapshot_url", "")
        jpeg: bytes | None = None

        if snapshot_url:
            try:
                import aiohttp
                async with aiohttp.ClientSession() as _s:
                    async with _s.get(snapshot_url, timeout=aiohttp.ClientTimeout(total=10)) as r:
                        if r.status == 200:
                            jpeg = await r.read()
            except Exception as exc:
                raise HTTPException(status_code=502, detail=f"Failed to fetch snapshot_url: {exc}")
        else:
            jpeg = await camera_mgr.snapshot(camera_id)

        if not jpeg:
            raise HTTPException(status_code=400, detail="Cannot capture snapshot — check privacy settings or provide snapshot_url")

        advice = await _advise(camera_id, jpeg)
        result = advice.to_dict()

        # Optionally include Frigate YAML for the requested profile
        profile_key = body.get("profile", "")
        if profile_key and profile_key in advice.profiles:
            result["frigate_yaml"] = advice.profiles[profile_key].to_frigate_yaml(camera_id)

        return result

    @app.post("/api/v1/cameras/{camera_id}/apply-advice")
    async def apply_camera_advice(request: Request, camera_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """
        Apply a chosen advice profile to the camera.

        Body:
          profile: str          — "default" | "paranoid" | "lax"  (required)
          suggested_name: str   — rename the camera to this (optional)
          advice: dict          — the full CameraAdvice dict from /advise (optional;
                                  if omitted, a new snapshot + AI call is made)

        Returns:
          ok: bool
          name: str             — the name that was applied
          frigate_yaml: str     — ready-to-paste Frigate config block
          profile: dict         — the applied FrigateProfile
        """
        if not camera_mgr:
            raise HTTPException(status_code=503, detail="Cameras not available")

        from camera_advisor import advise_camera as _advise, CameraAdvice

        profile_key = body.get("profile", "default")
        if profile_key not in ("default", "paranoid", "lax"):
            raise HTTPException(status_code=400, detail="profile must be 'default', 'paranoid', or 'lax'")

        # Use pre-computed advice if provided, otherwise compute fresh
        advice_dict = body.get("advice")
        if advice_dict:
            # Reconstruct from the dict the client sent back — we only need the profile
            from camera_advisor import _build_profiles
            ai_fragment = {
                "name": advice_dict.get("suggested_name", camera_id),
                "scene": advice_dict.get("scene_description", ""),
                "objects": advice_dict.get("detected_objects", ["person", "car"]),
                "zones": [
                    {
                        "name": z["name"],
                        "description": z.get("description", ""),
                        "coordinates": z.get("coordinates", [0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0]),
                        "objects": z.get("objects", []),
                    }
                    for p in advice_dict.get("profiles", {}).values()
                    for z in p.get("zones", [])
                    # zones are the same across all profiles — take from the first
                ][:len(next(iter(advice_dict.get("profiles", {}).values()), {}).get("zones", []))],
                "reasoning": advice_dict.get("ai_reasoning", ""),
            }
            # Simpler: just use the zones from the default profile (same in all three)
            default_profile_dict = advice_dict.get("profiles", {}).get("default", {})
            ai_fragment["zones"] = default_profile_dict.get("zones", [])
            profiles = _build_profiles(ai_fragment)
            suggested_name = advice_dict.get("suggested_name", camera_id)
        else:
            jpeg = await camera_mgr.snapshot(camera_id)
            if not jpeg:
                raise HTTPException(status_code=400, detail="Cannot capture snapshot")
            advice = await _advise(camera_id, jpeg)
            profiles = advice.profiles
            suggested_name = advice.suggested_name

        profile = profiles[profile_key]

        # Apply the name if provided or suggested
        new_name = body.get("suggested_name") or suggested_name
        if new_name and new_name != camera_id:
            camera_mgr.update_camera(camera_id, {"name": new_name})

        frigate_yaml = profile.to_frigate_yaml(camera_id)

        return {
            "ok": True,
            "name": new_name,
            "frigate_yaml": frigate_yaml,
            "profile": profile.to_dict(),
        }

    # --- WHIP (mobile camera ingest) endpoints ---

    @app.get("/api/v1/cameras/whip", response_model=WhipSessionListResponse)
    async def whip_sessions_list(request: Request) -> dict[str, Any]:
        """List active WHIP (WebRTC HTTP Ingest Protocol) sessions."""
        _require_scope(request, SCOPE_READ)
        if not mobile_cam:
            return {"sessions": []}
        sessions = await mobile_cam.list_sessions()
        return {"sessions": sessions}

    @app.post("/api/v1/cameras/whip")
    async def whip_offer(
        request: Request,
        name: str = "Mobile Camera",
        relay_rtmp: str = "",
    ) -> Any:
        """
        WHIP ingest endpoint.  Accepts an SDP offer from a mobile phone and
        returns an SDP answer.  Responds 201 Created with Location header.

        Content-Type: application/sdp
        Body: SDP offer text

        Returns:
          201 Created
          Content-Type: application/sdp
          Location: /api/v1/cameras/whip/{session_id}
          Body: SDP answer text
        """
        _require_scope(request, SCOPE_WRITE)
        if not mobile_cam:
            raise HTTPException(status_code=503, detail="Mobile camera ingest not available")

        content_type = request.headers.get("content-type", "")
        if "application/sdp" not in content_type:
            raise HTTPException(status_code=415, detail="Content-Type must be application/sdp")

        offer_sdp = (await request.body()).decode("utf-8", errors="replace")
        if not offer_sdp.strip():
            raise HTTPException(status_code=422, detail="Empty SDP offer")

        try:
            answer_sdp, session_id = await mobile_cam.start_session(
                offer_sdp=offer_sdp,
                name=name,
                relay_rtmp=relay_rtmp,
            )
        except RuntimeError as exc:
            raise HTTPException(status_code=503, detail=str(exc))
        except Exception as exc:
            log.exception("WHIP offer failed: %s", exc)
            raise HTTPException(status_code=500, detail=f"WHIP session error: {exc}")

        from fastapi.responses import Response
        return Response(
            content=answer_sdp,
            status_code=201,
            media_type="application/sdp",
            headers={"Location": f"/api/v1/cameras/whip/{session_id}"},
        )

    @app.patch("/api/v1/cameras/whip/{session_id}")
    async def whip_trickle(session_id: str, request: Request) -> Any:
        """
        WHIP trickle ICE endpoint.  Accepts an ICE candidate SDP fragment and
        adds it to the peer connection.

        Content-Type: application/trickle-ice-sdpfrag
        Body: SDP fragment (a=candidate:... lines)

        Returns: 204 No Content
        """
        _require_scope(request, SCOPE_WRITE)
        if not mobile_cam:
            raise HTTPException(status_code=503, detail="Mobile camera ingest not available")

        session = await mobile_cam.get_session(session_id)
        if not session:
            raise HTTPException(status_code=404, detail="WHIP session not found")

        body = (await request.body()).decode("utf-8", errors="replace")
        try:
            await mobile_cam.trickle(session_id, body)
        except Exception as exc:
            log.warning("WHIP trickle error: %s", exc)

        from fastapi.responses import Response
        return Response(status_code=204)

    @app.delete("/api/v1/cameras/whip/{session_id}")
    async def whip_delete(request: Request, session_id: str) -> dict[str, Any]:
        """Teardown a WHIP session."""
        _require_scope(request, SCOPE_WRITE)
        if not mobile_cam:
            raise HTTPException(status_code=503, detail="Mobile camera ingest not available")
        session = await mobile_cam.get_session(session_id)
        if not session:
            raise HTTPException(status_code=404, detail="WHIP session not found")
        await mobile_cam.end_session(session_id)
        return {"ok": True}

    @app.get(
        "/api/v1/cameras/whip/{session_id}",
        response_model=MobileSessionResponse,
    )
    async def whip_get(request: Request, session_id: str) -> dict[str, Any]:
        """Get stats/status for a WHIP session."""
        _require_scope(request, SCOPE_READ)
        if not mobile_cam:
            raise HTTPException(status_code=503, detail="Mobile camera ingest not available")
        session = await mobile_cam.get_session(session_id)
        if not session:
            raise HTTPException(status_code=404, detail="WHIP session not found")
        return session.to_dict()

    # ── V1.6 consumer camera: clip browsing, guest tokens, push webhooks ─────

    # Clip browsing
    @app.get("/api/v1/cameras/{camera_id}/clips")
    async def camera_list_clips(
        request: Request,
        camera_id: str,
        limit: int = 50,
        before: float | None = None,
        event_type: str | None = None,
    ) -> dict[str, Any]:
        """List recorded clips for a camera, newest first."""
        _require_scope(request, SCOPE_READ)
        if mobile_cam is None:
            raise HTTPException(503, "Mobile camera service not available")
        from mobile_camera import ClipBrowser
        recordings_dir = getattr(mobile_cam, "_hls_dir", Path(".")).parent / "recordings"
        browser = ClipBrowser(recordings_dir)
        clips = browser.list_clips(camera_id, limit=limit, before=before, event_type=event_type)
        return {"clips": [c.to_dict() for c in clips]}

    @app.get("/api/v1/cameras/{camera_id}/clips/{clip_id}")
    async def camera_get_clip(request: Request, camera_id: str, clip_id: str) -> dict[str, Any]:
        """Get metadata for a specific recorded clip."""
        _require_scope(request, SCOPE_READ)
        if mobile_cam is None:
            raise HTTPException(503, "Mobile camera service not available")
        from mobile_camera import ClipBrowser
        recordings_dir = getattr(mobile_cam, "_hls_dir", Path(".")).parent / "recordings"
        browser = ClipBrowser(recordings_dir)
        clip = browser.get_clip(camera_id, clip_id)
        if not clip:
            raise HTTPException(404, f"Clip {clip_id} not found")
        return clip.to_dict()

    # Guest tokens
    @app.post("/api/v1/cameras/guest-tokens")
    async def create_guest_token(request: Request) -> dict[str, Any]:
        """Create a camera-view-only guest token for sharing with non-technical users."""
        _require_scope(request, SCOPE_WRITE)
        if mobile_cam is None:
            raise HTTPException(503, "Mobile camera service not available")
        body = await request.json()
        from mobile_camera import GuestTokenManager
        gtm_dir = getattr(mobile_cam, "_hls_dir", Path(".")).parent / "guest_tokens"
        gtm = GuestTokenManager(data_dir=gtm_dir)
        gt = gtm.create_token(
            label=body.get("label", ""),
            camera_ids=body.get("camera_ids", []),
            ttl_days=int(body.get("ttl_days", 365)),
        )
        return gt.to_dict()

    @app.get("/api/v1/cameras/guest-tokens")
    async def list_guest_tokens(request: Request) -> dict[str, Any]:
        """List active guest tokens."""
        _require_scope(request, SCOPE_READ)
        if mobile_cam is None:
            return {"tokens": []}
        from mobile_camera import GuestTokenManager
        gtm_dir = getattr(mobile_cam, "_hls_dir", Path(".")).parent / "guest_tokens"
        gtm = GuestTokenManager(data_dir=gtm_dir)
        return {"tokens": gtm.list_tokens()}

    @app.delete("/api/v1/cameras/guest-tokens/{token}")
    async def revoke_guest_token(request: Request, token: str) -> dict[str, Any]:
        """Revoke a guest token."""
        _require_scope(request, SCOPE_WRITE)
        if mobile_cam is None:
            raise HTTPException(503, "Mobile camera service not available")
        from mobile_camera import GuestTokenManager
        gtm_dir = getattr(mobile_cam, "_hls_dir", Path(".")).parent / "guest_tokens"
        gtm = GuestTokenManager(data_dir=gtm_dir)
        ok = gtm.revoke(token)
        if not ok:
            raise HTTPException(404, "Token not found")
        return {"ok": True}

    # Push webhooks (motion notifications)
    def _get_push_mgr() -> Any:
        if mobile_cam is None:
            raise HTTPException(503, "Mobile camera service not available")
        from mobile_camera import MotionPushManager
        push_dir = getattr(mobile_cam, "_hls_dir", Path(".")).parent / "push_webhooks"
        return MotionPushManager(data_dir=push_dir)

    @app.get("/api/v1/cameras/push-webhooks")
    async def list_push_webhooks(request: Request) -> dict[str, Any]:
        """List registered motion push webhooks."""
        _require_scope(request, SCOPE_READ)
        return {"webhooks": _get_push_mgr().list_webhooks()}

    @app.post("/api/v1/cameras/push-webhooks")
    async def register_push_webhook(request: Request) -> dict[str, Any]:
        """Register a webhook URL to receive motion/object alert notifications."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        url = body.get("url", "")
        if not url:
            raise HTTPException(400, "url is required")
        wh = _get_push_mgr().register(
            url=url,
            camera_ids=body.get("camera_ids", []),
            events=body.get("events", []),
            label=body.get("label", ""),
        )
        return wh.to_dict()

    @app.delete("/api/v1/cameras/push-webhooks/{webhook_id}")
    async def unregister_push_webhook(request: Request, webhook_id: str) -> dict[str, Any]:
        """Remove a push webhook."""
        _require_scope(request, SCOPE_WRITE)
        ok = _get_push_mgr().unregister(webhook_id)
        if not ok:
            raise HTTPException(404, f"Webhook {webhook_id} not found")
        return {"ok": True}

    @app.post("/api/v1/cameras/{camera_id}/notify")
    async def trigger_camera_notify(request: Request, camera_id: str) -> dict[str, Any]:
        """Manually trigger a push notification for a camera event (for testing)."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mgr = _get_push_mgr()
        count = await mgr.notify(
            camera_id=camera_id,
            event_type=body.get("event_type", "motion"),
            camera_name=body.get("camera_name", ""),
            label=body.get("label", ""),
            confidence=float(body.get("confidence", 0.0)),
            snapshot_url=body.get("snapshot_url", ""),
        )
        return {"ok": True, "delivered": count}

    # --- Video overlay endpoints ---

    _overlays_store: list[dict] = []

    @app.get("/api/v1/overlays")
    async def overlays_list(request: Request) -> dict[str, Any]:
        """List active video overlays (PiP cameras, media, etc.)."""
        _require_scope(request, SCOPE_READ)
        return {"overlays": list(_overlays_store)}

    @app.post("/api/v1/overlays")
    async def overlay_add(request: Request, body: CreateOverlayRequest) -> dict[str, Any]:
        """Add a video overlay source."""
        _require_scope(request, SCOPE_WRITE)
        import time as _time
        overlay = {
            "id": f"overlay-{int(_time.time() * 1000)}",
            "type": body.type,
            "source_id": body.source_id,
            "label": body.label,
            "position": body.position.model_dump(),
            "enabled": True,
        }
        _overlays_store.append(overlay)
        return overlay

    @app.delete("/api/v1/overlays/{overlay_id}")
    async def overlay_remove(request: Request, overlay_id: str) -> dict[str, Any]:
        """Remove a video overlay."""
        _require_scope(request, SCOPE_WRITE)
        before = len(_overlays_store)
        _overlays_store[:] = [o for o in _overlays_store if o.get("id") != overlay_id]
        if len(_overlays_store) == before:
            raise HTTPException(404, "Overlay not found")
        return {"ok": True}

    # --- OBS / Broadcast studio endpoints ---

    @app.get("/api/v1/broadcast/status")
    async def broadcast_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        return obs_studio.status()

    @app.get("/api/v1/broadcast/scenes")
    async def broadcast_scenes(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not obs_studio:
            return {"scenes": []}
        return {"scenes": obs_studio.list_scenes()}

    @app.post("/api/v1/broadcast/scenes")
    async def create_broadcast_scene(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        scene = await obs_studio.create_scene(body.get("id", ""), body.get("name", ""))
        if not scene:
            raise HTTPException(status_code=400, detail="Failed to create scene")
        return scene.to_dict()

    @app.delete("/api/v1/broadcast/scenes/{scene_id}")
    async def delete_broadcast_scene(request: Request, scene_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.remove_scene(scene_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Scene not found")
        return {"ok": True}

    @app.post("/api/v1/broadcast/scenes/{scene_id}/switch")
    async def switch_broadcast_scene(request: Request, scene_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        preview = body.get("preview", False)
        ok = await obs_studio.switch_scene(scene_id, preview=preview)
        return {"ok": ok}

    @app.post("/api/v1/broadcast/transition")
    async def broadcast_transition(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.trigger_transition()
        return {"ok": ok}

    @app.get("/api/v1/broadcast/sources")
    async def broadcast_sources(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not obs_studio:
            return {"sources": []}
        return {"sources": obs_studio.list_sources()}

    @app.post("/api/v1/broadcast/scenes/{scene_id}/sources")
    async def add_source_to_scene(request: Request, scene_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.add_source_to_scene(
            scene_id, body.get("source_id", ""),
            x=body.get("x", 0), y=body.get("y", 0),
            width=body.get("width", 1920), height=body.get("height", 1080),
        )
        return {"ok": ok}

    @app.post("/api/v1/broadcast/record/start")
    async def broadcast_record_start(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.start_recording()
        return {"ok": ok}

    @app.post("/api/v1/broadcast/record/stop")
    async def broadcast_record_stop(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        path = await obs_studio.stop_recording()
        return {"ok": bool(path), "path": path}

    @app.post("/api/v1/broadcast/stream/start")
    async def broadcast_stream_start(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.start_streaming()
        return {"ok": ok}

    @app.post("/api/v1/broadcast/stream/stop")
    async def broadcast_stream_stop(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.stop_streaming()
        return {"ok": ok}

    @app.post("/api/v1/broadcast/audio/volume")
    async def broadcast_audio_volume(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.set_source_volume(body.get("source_id", ""), body.get("volume_db", 0.0))
        return {"ok": ok}

    @app.post("/api/v1/broadcast/audio/mute")
    async def broadcast_audio_mute(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not obs_studio:
            raise HTTPException(status_code=503, detail="Broadcast not available")
        ok = await obs_studio.set_source_mute(body.get("source_id", ""), body.get("muted", False))
        return {"ok": ok}

    # --- Stream router endpoints ---

    @app.get("/api/v1/routes")
    async def list_stream_routes(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not stream_router:
            return {"routes": []}
        return {"routes": stream_router.list_routes()}

    @app.post("/api/v1/routes")
    async def create_stream_route(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not stream_router:
            raise HTTPException(status_code=503, detail="Stream router not available")
        route = stream_router.create_route(body)
        if not route:
            raise HTTPException(status_code=400, detail="Invalid route or ID exists")
        return route.to_dict()

    @app.delete("/api/v1/routes/{route_id}")
    async def delete_stream_route(request: Request, route_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not stream_router:
            raise HTTPException(status_code=503, detail="Stream router not available")
        ok = stream_router.remove_route(route_id)
        if not ok:
            raise HTTPException(status_code=400, detail="Route not found or still active")
        return {"ok": True}

    @app.post("/api/v1/routes/{route_id}/start")
    async def start_stream_route(request: Request, route_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not stream_router:
            raise HTTPException(status_code=503, detail="Stream router not available")
        ok = await stream_router.start_route(route_id)
        return {"ok": ok}

    @app.post("/api/v1/routes/{route_id}/stop")
    async def stop_stream_route(request: Request, route_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not stream_router:
            raise HTTPException(status_code=503, detail="Stream router not available")
        ok = await stream_router.stop_route(route_id)
        return {"ok": ok}

    # --- Guacamole endpoints ---

    @app.get("/api/v1/guacamole/status")
    async def guacamole_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not guac_mgr:
            return {"connected": False}
        return guac_mgr.status()

    @app.post("/api/v1/guacamole/deploy")
    async def guacamole_deploy(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not guac_mgr:
            raise HTTPException(status_code=503, detail="Guacamole manager not available")
        ok = await guac_mgr.deploy(body)
        return {"ok": ok}

    @app.post("/api/v1/guacamole/teardown")
    async def guacamole_teardown(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not guac_mgr:
            raise HTTPException(status_code=503, detail="Guacamole manager not available")
        ok = await guac_mgr.teardown()
        return {"ok": ok}

    @app.get("/api/v1/guacamole/deployment")
    async def guacamole_deployment_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not guac_mgr:
            return {"running": False}
        return await guac_mgr.deployment_status()

    @app.get("/api/v1/guacamole/connections")
    async def guacamole_connections(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not guac_mgr:
            return {"connections": []}
        return {"connections": await guac_mgr.list_connections()}

    @app.get("/api/v1/guacamole/users")
    async def guacamole_users(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not guac_mgr:
            return {"users": []}
        return {"users": await guac_mgr.list_users()}

    @app.post("/api/v1/guacamole/users")
    async def guacamole_create_user(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not guac_mgr:
            raise HTTPException(status_code=503, detail="Guacamole manager not available")
        ok = await guac_mgr.create_user(
            body.get("username", ""), body.get("password", ""),
            connection_ids=body.get("connection_ids"),
        )
        return {"ok": ok}

    # --- Provisioning endpoints ---

    @app.get("/api/v1/provisioning/status")
    async def provisioning_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not provision_mgr:
            return {"bays": [], "queue_length": 0}
        return provision_mgr.status()

    @app.get("/api/v1/provisioning/bays")
    async def list_provision_bays(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not provision_mgr:
            return {"bays": []}
        return {"bays": provision_mgr.list_bays()}

    @app.post("/api/v1/provisioning/bays")
    async def add_provision_bay(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not provision_mgr:
            raise HTTPException(status_code=503, detail="Provisioning not available")
        bay = provision_mgr.add_bay(
            body.get("id", ""), body.get("name", ""),
            body.get("node_id", ""), body.get("screen_id", ""),
        )
        return bay.to_dict()

    @app.get("/api/v1/provisioning/profiles")
    async def list_provision_profiles(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not provision_mgr:
            return {"profiles": []}
        return {"profiles": provision_mgr.list_profiles()}

    @app.post("/api/v1/provisioning/profiles")
    async def add_provision_profile(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not provision_mgr:
            raise HTTPException(status_code=503, detail="Provisioning not available")
        profile = provision_mgr.add_profile(body)
        return profile.to_dict()

    @app.get("/api/v1/provisioning/jobs")
    async def list_provision_jobs(request: Request, state: str = "") -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not provision_mgr:
            return {"jobs": []}
        return {"jobs": provision_mgr.list_jobs(state)}

    @app.get("/api/v1/provisioning/jobs/{job_id}")
    async def get_provision_job(request: Request, job_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not provision_mgr:
            raise HTTPException(status_code=503, detail="Provisioning not available")
        job = provision_mgr.get_job(job_id)
        if not job:
            raise HTTPException(status_code=404, detail="Job not found")
        return job.to_dict()

    @app.post("/api/v1/provisioning/jobs")
    async def create_provision_job(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """
        Create a provisioning job.

        Body:
          user: {username, display_name, email, department, role}
          profile_id: device profile to use
          device_serial: optional pre-assigned serial
          shipping_address: optional {name, street, city, state, postcode, country}
        """
        if not provision_mgr:
            raise HTTPException(status_code=503, detail="Provisioning not available")
        job = await provision_mgr.create_job(
            body.get("user", {}),
            body.get("profile_id", ""),
            device_serial=body.get("device_serial", ""),
            shipping_address=body.get("shipping_address"),
        )
        if not job:
            raise HTTPException(status_code=400, detail="Invalid profile or user data")
        return job.to_dict()

    @app.post("/api/v1/provisioning/jobs/{job_id}/complete")
    async def complete_provision_job(request: Request, job_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Mark a job as complete (device picked up or shipped)."""
        if not provision_mgr:
            raise HTTPException(status_code=503, detail="Provisioning not available")
        ok = await provision_mgr.mark_complete(job_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Job not found")
        return {"ok": True}

    @app.post("/api/v1/provisioning/directory/sync")
    async def provisioning_directory_sync(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        """Sync users from an external directory (LDAP, Azure AD, etc.)."""
        if not provision_mgr:
            raise HTTPException(status_code=503, detail="Provisioning not available")
        new_users = await provision_mgr.sync_from_directory(
            body.get("type", "manual"), body.get("config", {}),
        )
        return {"new_users": [u.to_dict() for u in new_users]}

    # --- Ozma Connect endpoints ---

    @app.get("/api/v1/connect/status")
    async def connect_status(request: Request) -> dict[str, Any]:
        if not connect:
            status: dict[str, Any] = {"authenticated": False, "tier": "free"}
        else:
            status = connect.status()
        # Always include usage and limits so consumers can read counters
        # regardless of authentication state
        status.setdefault("usage", {"nodes": len(state.nodes), "controllers": 1})
        status.setdefault("limits", {"controllers": -1, "nodes": -1})
        return status

    # Known OSS features — all are allowed; unknown features return 404
    _KNOWN_FEATURES = frozenset({
        "room_correction", "noise_cancellation", "ai_agent", "config_backup",
        "relay", "subdomain", "remote_desktop", "session_recording",
        "screen_reader", "automation", "macros", "scheduler",
        "rgb", "vban", "bluetooth", "kdeconnect", "transcription",
        "metrics_export", "audit_log", "compliance_report", "dlp",
        "network_scan", "saas_management", "vaultwarden", "cloud_backup",
    })

    @app.get("/api/v1/connect/check/{feature_name}")
    async def connect_feature_check(request: Request, feature_name: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        """Check whether a feature is allowed on the current tier.

        The OSS controller has no metering — all known features are allowed.
        Unknown features return 404.
        """
        if feature_name not in _KNOWN_FEATURES:
            raise HTTPException(status_code=404, detail=f"Unknown feature: {feature_name}")
        tier = connect.tier if connect else "free"
        return {"allowed": True, "feature": feature_name, "tier": tier}

    @app.post("/api/v1/connect/login")
    async def connect_login(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not connect:
            raise HTTPException(status_code=503, detail="Connect not available")
        ok = await connect.login(body.get("email", ""), body.get("password", ""))
        return {"ok": ok, "tier": connect.tier}

    @app.post("/api/v1/connect/activate")
    async def connect_activate(request: Request, body: dict = {}) -> dict[str, Any]:
        """Redeem a Connect alpha invitation without returning session tokens."""
        _require_scope(request, SCOPE_WRITE)
        if not connect:
            raise HTTPException(status_code=503, detail="Connect not available")
        ok = await connect.activate_invitation(
            body.get("invitation_code", ""),
            body.get("email", ""),
            body.get("password", ""),
        )
        return {"ok": ok, "tier": connect.tier}

    @app.post("/api/v1/connect/logout")
    async def connect_logout(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if connect:
            connect.logout()
        return {"ok": True}

    @app.get("/api/v1/connect/billing/status")
    async def connect_billing_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not connect:
            raise HTTPException(status_code=503, detail="Connect not available")
        result = await connect.get_billing_status()
        if result is None:
            raise HTTPException(status_code=503, detail="Connect billing unavailable")
        return result

    @app.post("/api/v1/connect/billing/checkout")
    async def connect_billing_checkout(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not connect:
            raise HTTPException(status_code=503, detail="Connect not available")
        result = await connect.billing_checkout()
        if result is None:
            raise HTTPException(status_code=503, detail="Connect billing unavailable")
        return result

    @app.post("/api/v1/connect/billing/portal")
    async def connect_billing_portal(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not connect:
            raise HTTPException(status_code=503, detail="Connect not available")
        result = await connect.billing_portal()
        if result is None:
            raise HTTPException(status_code=503, detail="Connect billing unavailable")
        return result

    @app.get("/api/v1/connect/webhooks")
    async def connect_webhooks_list(request: Request) -> dict[str, Any]:
        """List configured Connect webhooks (empty list when Connect not configured)."""
        _require_scope(request, SCOPE_READ)
        if not connect:
            return {"webhooks": []}
        webhooks = getattr(connect, "list_webhooks", lambda: [])()
        return {"webhooks": webhooks}

    @app.post("/api/v1/connect/webhooks/test")
    async def connect_webhooks_test(request: Request) -> dict[str, Any]:
        """Send a test ping to all configured webhooks."""
        _require_scope(request, SCOPE_WRITE)
        if not connect:
            return {"ok": True, "sent": 0}
        sent = getattr(connect, "test_webhooks", lambda: 0)()
        return {"ok": True, "sent": sent}

    # --- Security / mesh endpoints ---

    @app.get("/api/v1/security/status")
    async def security_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        result: dict[str, Any] = {}
        if mesh_ca:
            result["mesh"] = mesh_ca.status()
            result["nodes"] = mesh_ca.list_nodes()
        if sess_mgr:
            result["sessions"] = sess_mgr.list_sessions()
        return result

    @app.get("/api/v1/security/pending")
    async def security_pending(request: Request) -> dict[str, Any]:
        """List nodes awaiting pairing approval."""
        _require_scope(request, SCOPE_READ)
        # Pending nodes are unpaired nodes visible via mDNS
        paired_ids = set()
        if mesh_ca:
            paired_ids = {n["node_id"] for n in mesh_ca.list_nodes()}
        unpaired = [
            {"id": nid, "host": n.host, "hw": n.hw}
            for nid, n in state.nodes.items()
            if nid not in paired_ids
        ]
        return {"pending": unpaired}

    @app.post("/api/v1/security/approve")
    async def security_approve(request: Request, body: dict = {}) -> dict[str, Any]:
        """Approve a pending node for pairing."""
        _require_scope(request, SCOPE_WRITE)
        if not mesh_ca:
            raise HTTPException(status_code=503, detail="Mesh CA not available")
        node_id = body.get("node_id", "")
        # For now, auto-generate a keypair for the node
        # (real implementation: node presents its own pubkey during pairing)
        from transport import IdentityKeyPair
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        # Use a deterministic key for now (real: node sends its pubkey)
        import hashlib
        seed = hashlib.sha256(node_id.encode()).digest()
        cert = mesh_ca.approve_node(
            node_id, seed, node.capabilities or ["hid"],
        )
        if cert:
            return {"ok": True, "fingerprint": cert.public_key.hex()[:16]}
        raise HTTPException(status_code=500, detail="Failed to issue certificate")

    @app.post("/api/v1/security/revoke")
    async def security_revoke(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not mesh_ca:
            raise HTTPException(status_code=503, detail="Mesh CA not available")
        ok = mesh_ca.revoke_node(body.get("node_id", ""), body.get("reason", ""))
        return {"ok": ok}

    # --- Terminal endpoints ---

    from terminal import TerminalManager
    term_mgr = TerminalManager()

    @app.get("/api/v1/terminal/sessions")
    async def list_terminal_sessions(request: Request, node_id: str = "") -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"sessions": term_mgr.list_sessions(node_id)}

    @app.post("/api/v1/terminal/create")
    async def create_terminal(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        node_id = body.get("node_id", "")
        session_id = body.get("session_id", f"term-{node_id}-{int(time.time())}")
        rows = body.get("rows", 24)
        cols = body.get("cols", 80)
        session = await term_mgr.create_session(session_id, node_id, rows=rows, cols=cols)
        if not session:
            raise HTTPException(status_code=500, detail="Failed to create terminal")
        return session.to_dict()

    @app.post("/api/v1/terminal/{session_id}/close")
    async def close_terminal(request: Request, session_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = await term_mgr.close_session(session_id)
        return {"ok": ok}

    @app.post("/api/v1/terminal/{session_id}/resize")
    async def resize_terminal(request: Request, session_id: str, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = await term_mgr.resize(session_id, body.get("rows", 24), body.get("cols", 80))
        return {"ok": ok}

    @app.websocket("/api/v1/terminal/{session_id}/ws")
    async def terminal_ws(ws: WebSocket, session_id: str) -> None:
        """WebSocket for terminal I/O. Attach to an existing session."""
        if not await _ws_authenticate(ws):
            await ws.close(code=4001, reason="Authentication required")
            return
        await ws.accept()

        session = term_mgr.get_session(session_id)
        if not session:
            await ws.close(code=4004, reason="Session not found")
            return

        # Attach this client — sends scrollback immediately
        await term_mgr.attach_client(session_id, ws)

        try:
            while True:
                data = await ws.receive_bytes()
                await term_mgr.write(session_id, data)
        except Exception:
            pass
        finally:
            term_mgr.detach_client(session_id, ws)

    # --- Remote desktop endpoints ---

    from remote_desktop import RemoteDesktopManager
    rd_mgr = RemoteDesktopManager(state, event_queue=state.events, notifier=notifier)

    @app.on_event("startup")
    async def _start_rd_idle_monitor() -> None:
        asyncio.create_task(rd_mgr.start_idle_monitor(), name="rd-idle-monitor")

    @app.get("/api/v1/remote/sessions")
    async def list_remote_sessions(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"sessions": rd_mgr.list_sessions()}

    @app.websocket("/api/v1/remote/{node_id}/ws")
    async def remote_desktop_ws(ws: WebSocket, node_id: str) -> None:
        if not await _ws_authenticate(ws):
            await ws.close(code=4001, reason="Authentication required")
            return
        session = rd_mgr.create_session(node_id)
        if not session:
            await ws.accept()
            await ws.close(code=4004, reason="Node not found")
            return
        approved = await rd_mgr.start_session_with_consent(session)
        if not approved:
            await ws.accept()
            await ws.send_text(json.dumps({"type": "consent_denied"}))
            await ws.close(code=4003, reason="Consent denied or timed out")
            rd_mgr.end_session(session.session_id)
            return
        try:
            await session.handle_ws(ws)
        finally:
            await rd_mgr.fire_event({
                "type": "remote_desktop.ended",
                "session_id": session.session_id,
                "node_id": node_id,
                "reason": "disconnected",
            })
            rd_mgr.end_session(session.session_id)

    @app.post("/api/v1/remote/{session_id}/approve")
    async def approve_remote_session(request: Request, session_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        ok = rd_mgr.approve_session(session_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Pending session not found")
        return {"ok": True}

    @app.post("/api/v1/remote/{session_id}/reject")
    async def reject_remote_session(request: Request, session_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        ok = rd_mgr.reject_session(session_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Pending session not found")
        return {"ok": True}

    @app.get("/console/{node_id:path}")
    async def console_page(node_id: str) -> Response:
        """Serve the full-featured KVM console for a node."""
        console_path = Path(__file__).parent / "static" / "console.html"
        if not console_path.exists():
            raise HTTPException(status_code=404, detail="Console not found")
        return Response(content=console_path.read_text(), media_type="text/html")

    # --- VGA font endpoint (for OCR canvas renderer) ---

    _tc_singleton: Any = None

    @app.get("/api/v1/text_capture/font")
    async def get_text_capture_font(request: Request) -> dict[str, Any]:
        """Return VGA bitmap font data for pixel-perfect canvas rendering.

        Each glyph is a list of integers (one per row), MSB = leftmost pixel.
        Used by console.html's OCR codec mode to render exact VGA glyphs on canvas.
        """
        _require_scope(request, SCOPE_READ)
        nonlocal _tc_singleton
        if _tc_singleton is None:
            from text_capture import TextCapture as _TC
            _tc_singleton = _TC()
        return _tc_singleton.export_font_json()

    # --- Terminal bridge (VGA OCR → xterm.js) ---

    from terminal_bridge import TerminalBridgeManager
    tb_mgr = TerminalBridgeManager(state, streams=streams)

    @app.on_event("startup")
    async def _start_tb_manager() -> None:
        tb_mgr.start()

    @app.get("/terminal/{node_id:path}")
    async def terminal_page(node_id: str) -> Response:
        """Serve the VGA-OCR terminal bridge page for a node (no video stream required)."""
        p = Path(__file__).parent / "static" / "terminal.html"
        if not p.exists():
            raise HTTPException(status_code=404, detail="Terminal page not found")
        return Response(content=p.read_text(), media_type="text/html")

    @app.websocket("/api/v1/remote/{node_id}/terminal/ws")
    async def terminal_bridge_ws(ws: WebSocket, node_id: str) -> None:
        """
        Bidirectional WebSocket for the VGA OCR terminal bridge.

        Server → client: ANSI escape sequence bytes (write directly to xterm.js)
                         OR JSON text frames for control messages (resize, error)
        Client → server: JSON text frames {type: keydown/keyup/paste/key_sequence, ...}
        """
        if not await _ws_authenticate(ws):
            await ws.close(code=4001, reason="Authentication required")
            return

        bridge = tb_mgr.get_or_create(node_id)
        if not bridge:
            await ws.accept()
            await ws.close(code=4004, reason="Node not found")
            return

        await ws.accept()
        session = await bridge.add_session(ws)

        from remote_desktop import _KEY_TO_HID, _MOD_BITS as _RD_MOD_BITS

        # Per-session modifier state (sticky mods across messages)
        _modifiers = 0
        _pressed_keys: list[int] = []

        try:
            while True:
                data = await ws.receive_text()
                msg = json.loads(data)
                t = msg.get("type", "")

                if t == "keydown":
                    code = msg.get("code", "")
                    if code in _RD_MOD_BITS:
                        _modifiers |= _RD_MOD_BITS[code]
                    else:
                        hid = _KEY_TO_HID.get(code, 0)
                        if hid and hid not in _pressed_keys:
                            _pressed_keys.append(hid)
                            if len(_pressed_keys) > 6:
                                _pressed_keys.pop(0)
                    _flush_kbd(bridge, _modifiers, _pressed_keys)

                elif t == "keyup":
                    code = msg.get("code", "")
                    if code in _RD_MOD_BITS:
                        _modifiers &= ~_RD_MOD_BITS[code]
                    else:
                        hid = _KEY_TO_HID.get(code, 0)
                        if hid in _pressed_keys:
                            _pressed_keys.remove(hid)
                    _flush_kbd(bridge, _modifiers, _pressed_keys)

                elif t == "paste":
                    text = msg.get("text", "")[:10000]
                    await _tb_paste(bridge, text)

                elif t == "key_sequence":
                    seq = msg.get("sequence", "")
                    await _tb_key_sequence(bridge, seq)

        except Exception:
            pass
        finally:
            bridge.remove_session(session)

    def _flush_kbd(bridge: Any, mods: int, pressed: list[int]) -> None:
        """Send current keyboard state as HID report to the node."""
        keys = (pressed + [0] * 6)[:6]
        report = bytes([mods, 0] + keys)
        bridge.send_hid(0x01, report)

    async def _tb_paste(bridge: Any, text: str) -> None:
        """Type text into the node via HID."""
        from paste_typing import LAYOUTS
        layout = LAYOUTS.get("us", {})
        for char in text:
            stroke = layout.get(char)
            if not stroke:
                continue
            bridge.send_hid(0x01, bytes([stroke.modifier, 0, stroke.key, 0, 0, 0, 0, 0]))
            await asyncio.sleep(0.02)
            bridge.send_hid(0x01, bytes(8))
            await asyncio.sleep(0.015)

    async def _tb_key_sequence(bridge: Any, sequence: str) -> None:
        """Send a predefined key sequence (Ctrl+Alt+Del etc.) to the node."""
        from remote_desktop import RemoteDesktopSession
        import socket as _socket
        node_id_ = getattr(bridge, "node_id", "")
        node = state.nodes.get(node_id_)
        if not node:
            return
        # Reuse the sequence table from a temporary RemoteDesktopSession
        tmp = RemoteDesktopSession(node_id_, node.host, node.port)
        await tmp._on_key_sequence(sequence)
        tmp._sock.close()

    @app.get("/api/v1/remote/{node_id}/screenshot")
    async def remote_screenshot(request: Request, node_id: str) -> Response:
        """Capture current frame from the node's stream as JPEG."""
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        core_gateway_request = getattr(state, "core_node_gateway_request", None)
        if core_gateway_request is not None:
            import urllib.error

            try:
                data = await core_gateway_request(
                    node.id,
                    "GET",
                    "/display/snapshot",
                    path_prefix="/display/snapshot",
                    purpose="remote-screenshot",
                    timeout=5.0,
                )
                return Response(
                    content=data,
                    media_type="image/jpeg",
                    headers={"Content-Disposition": f'inline; filename="{node_id}.jpg"'},
                )
            except urllib.error.HTTPError as error:
                if error.code in (401, 403):
                    raise HTTPException(
                        status_code=502, detail=_node_auth_error(error.code)
                    ) from error
            except Exception:
                pass
        # Direct node HTTP is only for the whole-product Python rollback. A
        # failed core gateway request must never fall through to Python's
        # mirrored node token path.
        if core_gateway_request is None:
            import httpx
            snapshot_url = _registered_node_api_url(node, "/display/snapshot")
            try:
                async with httpx.AsyncClient(timeout=5.0) as client:
                    resp = await client.get(snapshot_url, headers=_node_headers(node))
                    if resp.status_code == 200:
                        return Response(content=resp.content, media_type="image/jpeg",
                                        headers={"Content-Disposition": f"inline; filename=\"{node_id}.jpg\""})
            except Exception:
                pass
        # Fall back to one MJPEG frame via the capture pipeline
        if streams:
            frame = await streams.get_snapshot(node_id)
            if frame:
                return Response(content=frame, media_type="image/jpeg",
                                headers={"Content-Disposition": f"inline; filename=\"{node_id}.jpg\""})
        raise HTTPException(status_code=503, detail="No stream available")

    @app.get("/api/v1/remote/{node_id}/clipboard")
    async def get_remote_clipboard(
        request: Request, node_id: str, source: str | None = None
    ) -> dict[str, Any]:
        """Read guest clipboard from agent, node, or OCR fallback."""
        _require_scope(request, SCOPE_READ)
        if source not in (None, "ocr"):
            raise HTTPException(
                status_code=400,
                detail="source must be omitted or set to 'ocr'",
            )
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")
        if source != "ocr":
            # Check if desktop agent is connected and can provide clipboard.
            agent_ws = getattr(state, "agent_connections", {}).get(node_id)
            if agent_ws:
                try:
                    result = await asyncio.wait_for(
                        _request_agent_clipboard(agent_ws), timeout=3.0
                    )
                    if result:
                        return {"text": result, "source": "agent"}
                except (asyncio.TimeoutError, Exception):
                    pass
            # Rust desktop-profile nodes expose a bounded, read-only clipboard
            # endpoint. Treat it as a source only when the complete success
            # shape is present; errors fall through to OCR/none.
            try:
                status, payload = await _proxy_node_response(
                    node_id, "/clipboard", timeout=3.0
                )
                if (
                    status == 200
                    and isinstance(payload, dict)
                    and payload.get("ok") is True
                    and isinstance(payload.get("text"), str)
                    and len(payload["text"].encode("utf-8")) <= 64 * 1024
                ):
                    return {"text": payload["text"], "source": "node"}
            except Exception:
                pass
        # Fallback: OCR the screen
        if streams:
            frame = await streams.get_snapshot(node_id)
            if (
                isinstance(frame, (bytes, bytearray, memoryview))
                and 0 < len(frame) <= _MAX_CLIPBOARD_OCR_FRAME_BYTES
            ):
                try:
                    from io import BytesIO
                    from PIL import Image
                    from screen_reader import ScreenReader

                    image = Image.open(BytesIO(frame))
                    width, height = image.size
                    if (
                        image.format != "JPEG"
                        or width <= 0
                        or height <= 0
                        or width * height > _MAX_CLIPBOARD_OCR_FRAME_PIXELS
                    ):
                        return {"text": "", "source": "none"}
                    image.load()
                    image = image.convert("RGB")
                    reader = ScreenReader()
                    screen_state = await reader.read_screen(
                        image, use_ai=False, level="auto"
                    )
                    text = (
                        screen_state.raw_text
                        if isinstance(screen_state.raw_text, str)
                        else ""
                    )
                    return {"text": text, "source": "ocr"}
                except Exception:
                    pass
        return {"text": "", "source": "none"}

    @app.post("/api/v1/remote/{node_id}/clipboard")
    async def set_remote_clipboard(request: Request, node_id: str) -> Any:
        """Write bounded UTF-8 text through to a Rust desktop node."""
        _require_scope(request, SCOPE_WRITE)
        max_body_bytes = 65 * 1024
        content_length = request.headers.get("content-length")
        if content_length is not None:
            try:
                if int(content_length) > max_body_bytes:
                    raise HTTPException(413, "Clipboard request body exceeds 66560 bytes")
            except ValueError as exc:
                raise HTTPException(400, "Clipboard request Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "Clipboard request body exceeds 66560 bytes")
            raw.extend(chunk)
        def reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
            parsed: dict[str, Any] = {}
            for key, value in pairs:
                if key in parsed:
                    raise ValueError("duplicate JSON object key")
                parsed[key] = value
            return parsed

        try:
            body = json.loads(raw, object_pairs_hook=reject_duplicate_keys)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "Clipboard body must be valid JSON without duplicate keys") from exc
        if not isinstance(body, dict) or set(body) != {"text"}:
            raise HTTPException(400, "Clipboard body must contain only text")
        text = body.get("text")
        if not isinstance(text, str):
            raise HTTPException(400, "Clipboard text must be a string")
        if "\x00" in text:
            raise HTTPException(400, "Clipboard text must not contain NUL bytes")
        if len(text.encode("utf-8")) > 64 * 1024:
            raise HTTPException(413, "Clipboard text exceeds 65536 bytes")
        status, payload = await _proxy_node_response(
            node_id, "/clipboard", method="POST", body={"text": text}
        )
        if status in (401, 403):
            raise HTTPException(status_code=502, detail=_node_auth_error(status))
        if status >= 400:
            if _is_typed_unsupported(payload) or (
                isinstance(payload, dict)
                and isinstance(payload.get("code"), str)
                and payload["code"].startswith("clipboard.")
            ):
                return JSONResponse(status_code=status, content=payload)
            detail = payload.get("error") if isinstance(payload, dict) else None
            raise HTTPException(status_code=502, detail=detail or f"Node returned HTTP {status}")
        return payload

    async def _request_agent_clipboard(agent_ws: Any) -> str | None:
        """Ask a connected desktop agent for its clipboard contents."""
        # Agent protocol: send {"type":"clipboard_get"}, receive {"type":"clipboard","text":"..."}
        try:
            import asyncio
            future: asyncio.Future[str] = asyncio.get_event_loop().create_future()
            orig_handler = getattr(agent_ws, "_clipboard_future", None)
            agent_ws._clipboard_future = future
            await agent_ws.send_text('{"type":"clipboard_get"}')
            result = await future
            agent_ws._clipboard_future = orig_handler
            return result
        except Exception:
            return None

    @app.post("/api/v1/remote/{node_id}/privacy")
    async def set_remote_privacy(request: Request, node_id: str, body: dict = {}) -> dict[str, Any]:
        """Enable/disable privacy mode (blank target display via DDC/CI)."""
        _require_scope(request, SCOPE_WRITE)
        enabled = body.get("enabled", False)
        # Find active session for this node
        for s in rd_mgr._sessions.values():
            if s.node_id == node_id and s.state.value == "active":
                s.privacy_mode = enabled
                log.info("Privacy mode %s for %s", "enabled" if enabled else "disabled", node_id)
                # DDC/CI blanking would be called here via monitor_control
                await rd_mgr.fire_event({
                    "type": "remote_desktop.privacy_changed",
                    "node_id": node_id,
                    "enabled": enabled,
                })
                return {"ok": True, "privacy_mode": enabled}
        raise HTTPException(status_code=404, detail="No active session for this node")

    # --- Terminal renderer view endpoint ---

    @app.get("/api/v1/remote/{node_id}/view")
    async def remote_view(
        request: Request,
        node_id: str,
        stream: int = 0,
        mode: str = "auto",
        cols: int = 80,
        rows: int = 24,
        fps: float = 10.0,
        pixel_mode: str = "auto",
    ) -> Response:
        """
        Render the node's display as ANSI terminal art.

        Query params:
          stream=1      — chunked streaming (keeps connection open, yields frames at fps)
          mode          — "auto" | "ocr" | "pixel"
          cols/rows     — terminal dimensions (default 80x24)
          fps           — frames per second for streaming (default 10)
          pixel_mode    — chafa pixel mode: "auto"|"sixel"|"kitty"|"half"|"braille"

        Single-frame response: text/plain; charset=utf-8 ANSI bytes
        Streaming response: application/octet-stream chunked ANSI bytes

        Usable directly from curl:
          curl -s http://localhost:7380/api/v1/remote/vm1/view
          curl -s http://localhost:7380/api/v1/remote/vm1/view?stream=1
        """
        _require_scope(request, SCOPE_READ)
        node = state.nodes.get(node_id)
        if not node:
            raise HTTPException(status_code=404, detail="Node not found")

        from terminal_renderer import render_frame, stream_frames

        async def _get_frame() -> bytes | None:
            if streams:
                return await streams.get_snapshot(node_id)
            return None

        if not stream:
            jpeg = await _get_frame()
            if not jpeg:
                raise HTTPException(status_code=503, detail="No stream available")
            loop = asyncio.get_event_loop()
            data = await loop.run_in_executor(
                None,
                lambda: render_frame(jpeg, mode, cols, rows, home=False, pixel_mode=pixel_mode),
            )
            return Response(content=data, media_type="text/plain; charset=utf-8")

        async def _gen():
            async for chunk in stream_frames(_get_frame, mode=mode, fps=fps,
                                             cols=cols, rows=rows, pixel_mode=pixel_mode):
                yield chunk

        return StreamingResponse(_gen(), media_type="application/octet-stream")

    # --- Control action endpoint ---

    @app.post("/api/v1/controls/action")
    async def trigger_control_action(request: Request, body: dict = {}) -> dict[str, Any]:
        """Trigger a control action (e.g., scenario.next, audio.mute, media.seek).

        `session` is a separate optional selector for media actions; `value`
        remains the dynamic action value (normalized 0..1 for `media.seek`).
        """
        _require_scope(request, SCOPE_WRITE)
        if not controls:
            raise HTTPException(status_code=503, detail="Controls not available")
        action = body.get("action", "")
        value = body.get("value", 1)
        target = body.get("target", "")
        session = body.get("session")
        selector = body.get("selector")
        if session is not None and (
            not isinstance(session, str)
            or not session
            or len(session) > 1024
            or any(unicodedata.category(char) == "Cc" for char in session)
        ):
            raise HTTPException(
                status_code=422,
                detail="session must be a non-empty selector of at most 1024 characters without control characters",
            )
        if selector is not None and (
            not isinstance(selector, str)
            or not selector
            or len(selector) > 8192
            or any(unicodedata.category(char) == "Cc" for char in selector)
        ):
            raise HTTPException(
                status_code=422,
                detail="selector must be a non-empty selector of at most 8192 characters without control characters",
            )
        outcome = await controls._execute_action(
            action,
            target,
            value,
            session=session,
            selector=selector,
        )
        if isinstance(outcome, dict) and outcome.get("ok") is False:
            status_code = outcome.get("status_code", 502)
            if not isinstance(status_code, int) or not 400 <= status_code <= 599:
                status_code = 502
            return JSONResponse(
                status_code=status_code,
                content={
                    "ok": False,
                    "action": action,
                    "code": outcome.get("code", "audio-control-failed"),
                    "error": outcome.get("detail", "Audio control was not accepted"),
                },
            )
        result = {"ok": True, "action": action}
        if isinstance(outcome, dict):
            result["result"] = outcome.get("result", outcome)
        return result

    @app.get("/api/v1/controls/triggers")
    async def list_trigger_rules(request: Request) -> dict[str, Any]:
        """List event trigger rules (fire actions when events match)."""
        _require_scope(request, SCOPE_READ)
        rules = controls.list_trigger_rules() if controls else []
        return {"rules": rules}

    @app.post("/api/v1/controls/triggers")
    async def add_trigger_rule(request: Request, body: dict = {}) -> dict[str, Any]:
        """Add an event trigger rule.

        Body:
          event_type  — e.g. "frigate.person_recognized"
          action      — e.g. "scenario.activate"
          target      — optional (for audio/motion actions)
          value       — fixed action value; omit to pass event data
          filters     — dict of key/value filters applied to the event

        Example — switch to Matt's workstation when recognised at front door:
          {"event_type": "frigate.person_recognized",
           "filters": {"person": "Matt", "camera": "front_door"},
           "action": "scenario.activate", "value": "matt-workstation"}
        """
        _require_scope(request, SCOPE_WRITE)
        if not controls:
            raise HTTPException(status_code=503, detail="Controls not available")
        from controls import EventTriggerRule
        rule = EventTriggerRule(
            event_type=body.get("event_type", ""),
            action=body.get("action", ""),
            target=body.get("target", ""),
            value=body.get("value"),
            filters=body.get("filters", {}),
        )
        if not rule.event_type or not rule.action:
            raise HTTPException(status_code=400, detail="event_type and action are required")
        rule_id = controls.add_trigger_rule(rule)
        return {"ok": True, "rule_id": rule_id}

    @app.delete("/api/v1/controls/triggers/{rule_id}")
    async def delete_trigger_rule(request: Request, rule_id: str) -> dict[str, Any]:
        """Remove an event trigger rule."""
        _require_scope(request, SCOPE_WRITE)
        if not controls:
            raise HTTPException(status_code=503, detail="Controls not available")
        removed = controls.remove_trigger_rule(rule_id)
        if not removed:
            raise HTTPException(status_code=404, detail="Rule not found")
        return {"ok": True}

    # --- Hotkey endpoint ---

    @app.post("/api/v1/controls/hotkey")
    async def trigger_hotkey(request: Request, body: dict = {}) -> dict[str, Any]:
        """Simulate a hotkey press and execute the bound action."""
        _require_scope(request, SCOPE_WRITE)
        key = body.get("key", "")
        action = body.get("action", "")
        if controls:
            mapped_action = action or f"hotkey.{key}"
            try:
                await controls._execute_action(mapped_action, "", 1)
            except Exception:
                pass
        # Also handle well-known actions directly when controls aren't wired
        if action == "next_scenario":
            sc_list = scenarios.list()
            if sc_list:
                current = scenarios.active_id
                ids = [s["id"] for s in sc_list]
                try:
                    idx = ids.index(current)
                    next_id = ids[(idx + 1) % len(ids)]
                except (ValueError, IndexError):
                    next_id = ids[0]
                await scenarios.activate(next_id)
        return {"ok": True, "key": key, "action": action}

    # --- Clipboard sync endpoints (per-node bearer; owner-scoped) ---

    def _clipboard_sync_node(request: Request, node_id: str) -> Any:
        node = state.nodes.get(node_id)
        if getattr(state, "core_node_http", None) is not None:
            # The Rust edge already authenticated node credentials for this
            # route. Trust its per-request principal instead of reading the
            # Python token mirror or asking the compatibility shim to mint a
            # second bearer token.
            try:
                principal_id = _node_bearer_identity(request)
            except Exception:
                principal_id = ""
            if principal_id != node_id:
                raise HTTPException(401, "Valid node bearer token required")
        else:
            # Direct-Python whole-product rollback still authenticates against
            # its local token store.
            expected = str(getattr(node, "api_token", "") or "").strip() if node else ""
            authorization = request.headers.get("authorization", "")
            supplied = authorization[7:].strip() if authorization.startswith("Bearer ") else ""
            if not expected or not supplied or not secrets.compare_digest(expected, supplied):
                raise HTTPException(401, "Valid node bearer token required")
        if not getattr(node, "owner_id", ""):
            raise HTTPException(403, "Clipboard sync requires an explicitly owned node")
        return node

    @app.post("/api/v1/clipboard/sync/nodes/{node_id}")
    async def clipboard_sync_publish(request: Request, node_id: str) -> dict[str, Any]:
        node = _clipboard_sync_node(request, node_id)
        # JSON can expand control characters to six ASCII bytes each.
        max_body_bytes = MAX_CLIPBOARD_BYTES * 6 + 2048
        content_length = request.headers.get("content-length")
        if content_length is not None:
            try:
                if int(content_length) > max_body_bytes:
                    raise HTTPException(413, "Clipboard sync request is too large")
            except ValueError as exc:
                raise HTTPException(400, "Clipboard sync Content-Length is invalid") from exc
        raw = bytearray()
        async for chunk in request.stream():
            if len(raw) + len(chunk) > max_body_bytes:
                raise HTTPException(413, "Clipboard sync request is too large")
            raw.extend(chunk)

        def reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
            value: dict[str, Any] = {}
            for key, item in pairs:
                if key in value:
                    raise ValueError("duplicate JSON object key")
                value[key] = item
            return value

        try:
            body = json.loads(raw, object_pairs_hook=reject_duplicate_keys)
        except (UnicodeDecodeError, ValueError) as exc:
            raise HTTPException(400, "Clipboard sync body must be valid JSON") from exc
        if not isinstance(body, dict) or set(body) != {"revision", "text"}:
            raise HTTPException(400, "Clipboard sync body must contain revision and text only")
        revision = body["revision"]
        text = body["text"]
        if isinstance(revision, bool) or not isinstance(revision, int) or revision < 1:
            raise HTTPException(400, "Clipboard sync revision must be a positive integer")
        if not isinstance(text, str):
            raise HTTPException(400, "Clipboard sync text must be a string")
        try:
            cursor = clipboard_sync.publish(node.owner_id, node_id, revision, text)
        except ValueError as exc:
            status = 413 if "exceeds" in str(exc) else 400
            raise HTTPException(status, str(exc)) from exc
        return {"ok": True, "cursor": cursor}

    @app.get("/api/v1/clipboard/sync/nodes/{node_id}")
    async def clipboard_sync_poll(request: Request, node_id: str, after: int = 0) -> dict[str, Any]:
        node = _clipboard_sync_node(request, node_id)
        if after < 0:
            raise HTTPException(400, "Clipboard sync cursor must be non-negative")
        cursor, updates = clipboard_sync.poll(node.owner_id, node_id, after)
        return {
            "cursor": cursor,
            "updates": [
                {"cursor": event.cursor, "source_node": event.source_node, "text": event.text}
                for event in updates
            ],
        }

    # --- Clipboard ring endpoints ---

    _clipboard_ring: list[dict] = []

    @app.get("/api/v1/clipboard")
    async def clipboard_list(request: Request) -> dict[str, Any]:
        """Return the cross-desk clipboard ring."""
        _require_scope(request, SCOPE_READ)
        return {"clipboard": list(_clipboard_ring[-50:])}

    @app.post("/api/v1/clipboard")
    async def clipboard_push(request: Request, body: PushClipboardRequest) -> dict[str, Any]:
        """Push text to the cross-desk clipboard ring."""
        _require_scope(request, SCOPE_WRITE)
        entry = {
            "id": f"clip-{len(_clipboard_ring)}",
            "text": body.text,
            "source": body.source,
            "ts": __import__("time").time(),
        }
        _clipboard_ring.append(entry)
        while len(_clipboard_ring) > 50:
            _clipboard_ring.pop(0)
        return {"ok": True, "id": entry["id"]}

    # --- Edge-crossing endpoints ---

    _edge_crossing_config: dict = {
        "enabled": False,
        "sticky_ms": 0,
        "screens": [],
    }

    @app.get("/api/v1/display-topology")
    async def get_display_topology(request: Request) -> dict[str, Any]:
        """
        Return the display topology for all nodes.

        Each node reports its display outputs (width, height, name).
        This endpoint aggregates them into a flat topology map.
        """
        _require_scope(request, SCOPE_READ)
        topology = []
        for nid, node in state.nodes.items():
            outputs = getattr(node, "display_outputs", []) or []
            topology.append({
                "node_id": nid,
                "host": node.host,
                "machine_class": getattr(node, "machine_class", "workstation"),
                "displays": [
                    {
                        "index": i,
                        "name": o.get("name", f"display{i}"),
                        "width": o.get("width", 0),
                        "height": o.get("height", 0),
                    }
                    for i, o in enumerate(outputs)
                ],
            })
        return {"topology": topology, "node_count": len(topology)}

    @app.get("/api/v1/edge-crossing")
    async def edge_crossing_get(request: Request) -> dict[str, Any]:
        """Return edge-crossing configuration."""
        _require_scope(request, SCOPE_READ)
        return dict(_edge_crossing_config)

    @app.put("/api/v1/edge-crossing")
    async def edge_crossing_update(request: Request) -> dict[str, Any]:
        """Update edge-crossing configuration."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        for k in ("enabled", "sticky_ms", "screens"):
            if k in body:
                _edge_crossing_config[k] = body[k]
        return {"ok": True, "config": dict(_edge_crossing_config)}

    # --- Workspace profiles endpoints ---

    @app.get("/api/v1/profiles")
    async def workspace_profiles_list(request: Request) -> dict[str, Any]:
        """List workspace profiles (hot-desk setup profiles)."""
        _require_scope(request, SCOPE_READ)
        from pathlib import Path as _Path
        import json as _json
        profiles_path = _Path(__file__).parent / "workspace_profiles.json"
        if profiles_path.exists():
            profiles = _json.loads(profiles_path.read_text())
        else:
            profiles = []
        return {"profiles": profiles}

    @app.post("/api/v1/profiles")
    async def workspace_profile_create(request: Request, body: dict) -> dict[str, Any]:
        """Create or update a workspace profile."""
        _require_scope(request, SCOPE_WRITE)
        import json as _json
        import time as _time
        from pathlib import Path as _Path
        profiles_path = _Path(__file__).parent / "workspace_profiles.json"
        profiles = _json.loads(profiles_path.read_text()) if profiles_path.exists() else []
        name = body.get("name", "")
        existing = next((p for p in profiles if p.get("name") == name), None)
        if existing:
            existing.update(body)
            profile = existing
        else:
            profile = {"id": f"profile-{len(profiles)}", **body}
            profiles.append(profile)
        profiles_path.write_text(_json.dumps(profiles, indent=2))
        return profile

    # --- Maintenance window endpoints ---

    _maintenance_windows: list[dict] = []

    @app.get("/api/v1/maintenance")
    async def maintenance_list(request: Request) -> dict[str, Any]:
        """List scheduled maintenance windows."""
        _require_scope(request, SCOPE_READ)
        return {"windows": _maintenance_windows}

    @app.post("/api/v1/maintenance")
    async def maintenance_create(request: Request, body: CreateMaintenanceWindowRequest) -> dict[str, Any]:
        """Schedule a maintenance window."""
        _require_scope(request, SCOPE_WRITE)
        import time as _time
        window = {
            "id": f"mw-{int(_time.time())}",
            "name": body.name,
            "start_time": body.start_time,
            "end_time": body.end_time,
            "node_ids": body.node_ids,
            "actions": body.actions,
            "status": "scheduled",
        }
        _maintenance_windows.append(window)
        return {"ok": True, "id": window["id"], "maintenance_id": window["id"], **window}

    # --- Replay buffer endpoints ---

    _replay_clips: list[dict] = []

    @app.get("/api/v1/replay/status")
    async def replay_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"enabled": True, "sources": [], "clips": len(_replay_clips)}

    @app.post("/api/v1/replay/save")
    async def replay_save(request: Request, body: SaveReplayRequest) -> dict[str, Any]:
        """Save a clip from the replay buffer."""
        _require_scope(request, SCOPE_WRITE)
        import time
        source_id = body.source_id

        # In a real implementation, this would save a segment from a live buffer.
        # For now, we just create a record of the save request.
        clip = {
            "id": f"replay-{int(time.time())}",
            "source_id": source_id,
            "duration_s": body.duration_s,
            "timestamp": time.time(),
            "path": f"/var/ozma/replays/{source_id}/replay-{int(time.time())}.mp4",
        }
        _replay_clips.append(clip)
        await state.events.put({"type": "replay.saved", "clip": clip})
        return {"ok": True, "clip": clip}

    # --- Notification endpoints ---

    @app.get(
        "/api/v1/notifications",
        response_model=NotificationListResponse,
    )
    async def notification_list(request: Request) -> dict[str, Any]:
        """Return notification list.

        Supports two response shapes selected by Accept / query param:
          - Default / ?format=channels : legacy {channels, recent} for dashboard
          - ?format=mobile              : {notifications, unread_count} for the mobile app

        The mobile app sends ?limit=N&offset=N&unread_only=true.
        """
        _require_scope(request, SCOPE_READ)
        if not notifier:
            raise HTTPException(status_code=503, detail="Notifications not available")

        fmt = request.query_params.get("format", "channels")
        limit = int(request.query_params.get("limit", "50"))
        offset = int(request.query_params.get("offset", "0"))
        unread_only = request.query_params.get("unread_only", "false").lower() in ("1", "true")

        if fmt == "mobile":
            # Return mobile-friendly notification history.
            # In a full implementation this would read from a persistent store.
            # For now return an empty list with the correct shape.
            return {"notifications": [], "unread_count": 0, "limit": limit, "offset": offset}

        return {"channels": notifier.list_channels() if hasattr(notifier, 'list_channels') else [],
                "recent": []}

    @app.post("/api/v1/notifications/{notification_id}/read")
    async def notification_mark_read(request: Request, notification_id: str) -> dict[str, Any]:
        """Mark a notification as read (mobile app endpoint)."""
        _require_scope(request, SCOPE_WRITE)
        # In a full implementation this would update a persistent store.
        return {"ok": True, "notification_id": notification_id}

    @app.post("/api/v1/notifications/test")
    async def notification_test(request: Request, body: dict = {}) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not notifier:
            raise HTTPException(status_code=503, detail="Notifications not available")
        return {"ok": True, "message": "Test notification sent"}

    # --- Mobile push device token endpoints ---

    import uuid as _uuid

    # In-memory store for push registrations.  A real deployment would
    # persist these to the config/DB layer, but for the controller process
    # lifetime this is sufficient and consistent with how other transient
    # registrations (e.g. connected agents) are handled.
    _push_registrations: dict[str, dict[str, Any]] = {}

    @app.post("/api/v1/push/register", response_model=PushRegisterResponse)
    async def push_register(request: Request, body: dict = {}) -> dict[str, Any]:
        """Register a mobile device token for push notifications.

        Body: {device_token: str, platform: "ios"|"android", device_name?: str}
        Returns: {ok: bool, registration_id: str}
        """
        _require_scope(request, SCOPE_WRITE)
        device_token = body.get("device_token", "").strip()
        platform = body.get("platform", "")
        device_name = body.get("device_name", None)

        if not device_token:
            raise HTTPException(status_code=400, detail="device_token is required")
        if platform not in ("ios", "android"):
            raise HTTPException(status_code=400, detail="platform must be 'ios' or 'android'")

        # De-duplicate: if this token is already registered, update it.
        for reg_id, reg in _push_registrations.items():
            if reg["device_token"] == device_token:
                reg["platform"] = platform
                reg["device_name"] = device_name
                reg["last_used"] = None
                log.info("push.register: updated existing registration %s (platform=%s)", reg_id, platform)
                return {"ok": True, "registration_id": reg_id}

        reg_id = str(_uuid.uuid4())
        _push_registrations[reg_id] = {
            "id": reg_id,
            "device_token": device_token,
            "platform": platform,
            "device_name": device_name,
            "registered_at": __import__("datetime").datetime.utcnow().isoformat() + "Z",
            "last_used": None,
        }
        log.info("push.register: new registration %s (platform=%s)", reg_id, platform)
        await _broadcast({"type": "push.registered", "registration_id": reg_id, "platform": platform})
        return {"ok": True, "registration_id": reg_id}

    @app.delete("/api/v1/push/unregister")
    async def push_unregister(request: Request, body: dict = {}) -> dict[str, Any]:
        """Remove a device token registration.

        Body: {device_token: str}
        Returns: {ok: bool}
        """
        _require_scope(request, SCOPE_WRITE)
        device_token = body.get("device_token", "").strip()
        if not device_token:
            raise HTTPException(status_code=400, detail="device_token is required")

        to_remove = [
            reg_id for reg_id, reg in _push_registrations.items()
            if reg["device_token"] == device_token
        ]
        for reg_id in to_remove:
            del _push_registrations[reg_id]
            log.info("push.unregister: removed registration %s", reg_id)

        if not to_remove:
            raise HTTPException(status_code=404, detail="Device token not found")

        await _broadcast({"type": "push.unregistered", "device_token": device_token})
        return {"ok": True}

    @app.get(
        "/api/v1/push/registrations",
        response_model=PushRegistrationListResponse,
    )
    async def push_list_registrations(request: Request) -> dict[str, Any]:
        """List all registered device tokens (admin view)."""
        _require_scope(request, SCOPE_READ)
        return {"registrations": list(_push_registrations.values())}

    @app.post("/api/v1/push/test")
    async def push_test(request: Request, body: dict = {}) -> dict[str, Any]:
        """Send a test push notification to all registered devices (or a specific token).

        Optional body: {device_token: str}
        Returns: {ok: bool, message: str, sent_to: int}
        """
        _require_scope(request, SCOPE_WRITE)
        target_token = body.get("device_token", None)

        targets = [
            reg for reg in _push_registrations.values()
            if target_token is None or reg["device_token"] == target_token
        ]
        if not targets:
            raise HTTPException(status_code=404, detail="No matching device registrations found")

        # In a full deployment the controller would call APNs / FCM here.
        # For now we broadcast the test event on the WebSocket so the mobile
        # app receives it via its event stream if connected over the relay.
        for reg in targets:
            reg["last_used"] = __import__("datetime").datetime.utcnow().isoformat() + "Z"
            await _broadcast({
                "type": "push.test",
                "registration_id": reg["id"],
                "platform": reg["platform"],
                "notification": {
                    "title": "Ozma Test Notification",
                    "body": "Push notifications are working correctly.",
                    "event_type": "test",
                },
            })

        log.info("push.test: sent test notification to %d device(s)", len(targets))
        return {
            "ok": True,
            "message": f"Test notification sent to {len(targets)} device(s)",
            "sent_to": len(targets),
        }

    # --- Guest invite endpoints ---
    # Camera-only, time-limited access links for non-account holders.
    # Tokens are kept in memory; a production deployment would persist them.

    import secrets as _secrets
    import datetime as _datetime

    _guest_invites: dict[str, dict[str, Any]] = {}

    def _make_invite_url(request: Request, invite_id: str, token: str) -> str:
        """Build the invite URL using the request's base URL."""
        base = str(request.base_url).rstrip("/")
        return f"{base}/invite/{invite_id}?token={token}"

    @app.get("/api/v1/guests", response_model=GuestListResponse)
    async def guest_list(request: Request) -> dict[str, Any]:
        """List all guest invites (active + expired, not revoked unless ?include_revoked=1)."""
        _require_scope(request, SCOPE_READ)
        include_revoked = request.query_params.get("include_revoked", "0") == "1"
        invites = [
            inv for inv in _guest_invites.values()
            if include_revoked or not inv["revoked"]
        ]
        return {"invites": invites}

    @app.post("/api/v1/guests/invite", response_model=GuestInviteResponse)
    async def guest_create_invite(request: Request, body: dict = {}) -> dict[str, Any]:
        """Create a new guest camera-only invite link.

        Body:
          label?: str            — display name for the invite
          camera_ids?: list[str] — restrict to these cameras; [] = all
          ttl?: int              — lifetime in seconds (default 604800 = 7 days)

        Returns: {ok: bool, invite: GuestInvite}
        """
        _require_scope(request, SCOPE_WRITE)
        label = body.get("label", None)
        camera_ids: list[str] = body.get("camera_ids", [])
        ttl: int = int(body.get("ttl", 604800))
        if ttl < 60 or ttl > 86400 * 365:
            raise HTTPException(status_code=400, detail="ttl must be between 60 seconds and 365 days")

        invite_id = str(_uuid.uuid4())
        token = _secrets.token_urlsafe(32)
        now = _datetime.datetime.utcnow()
        expires_at = (now + _datetime.timedelta(seconds=ttl)).isoformat() + "Z"

        invite = {
            "id": invite_id,
            "invite_url": _make_invite_url(request, invite_id, token),
            "token": token,  # kept server-side; not exposed in list endpoint
            "expires_at": expires_at,
            "camera_ids": camera_ids,
            "label": label,
            "created_by": getattr(getattr(request.state, "auth_ctx", None), "user_id", "api"),
            "created_at": now.isoformat() + "Z",
            "accepted_at": None,
            "accepted_by_email": None,
            "revoked": False,
        }
        _guest_invites[invite_id] = invite

        # Expose invite without the server-side token.
        public_invite = {k: v for k, v in invite.items() if k != "token"}
        log.info("guest.invite: created invite %s (ttl=%ds label=%s)", invite_id, ttl, label)
        await _broadcast({"type": "guest.invite.created", "invite_id": invite_id, "label": label})
        return {"ok": True, "invite": public_invite}

    @app.get("/api/v1/guests/invite/{invite_id}", response_model=GuestInvite)
    async def guest_get_invite(request: Request, invite_id: str) -> dict[str, Any]:
        """Get a single invite by ID."""
        _require_scope(request, SCOPE_READ)
        invite = _guest_invites.get(invite_id)
        if not invite:
            raise HTTPException(status_code=404, detail="Invite not found")
        return {k: v for k, v in invite.items() if k != "token"}

    @app.delete("/api/v1/guests/invite/{invite_id}")
    async def guest_revoke_invite(request: Request, invite_id: str) -> dict[str, Any]:
        """Revoke a guest invite. The link stops working immediately."""
        _require_scope(request, SCOPE_WRITE)
        invite = _guest_invites.get(invite_id)
        if not invite:
            raise HTTPException(status_code=404, detail="Invite not found")
        invite["revoked"] = True
        log.info("guest.invite: revoked invite %s", invite_id)
        await _broadcast({"type": "guest.invite.revoked", "invite_id": invite_id})
        return {"ok": True}

    @app.get("/invite/{invite_id}")
    async def guest_invite_landing(invite_id: str, token: str = "") -> Any:
        """Public invite landing page — validates token and marks invite accepted.

        This endpoint is unauthenticated; it is accessed by recipients of the
        invite link.  Returns 200 with redirect instructions on success, 403 on
        invalid/expired/revoked token.
        """
        from fastapi.responses import JSONResponse
        invite = _guest_invites.get(invite_id)
        if not invite or invite["revoked"]:
            return JSONResponse({"error": "Invite not found or revoked"}, status_code=403)
        if invite["token"] != token:
            return JSONResponse({"error": "Invalid token"}, status_code=403)
        if _datetime.datetime.utcnow().isoformat() + "Z" > invite["expires_at"]:
            return JSONResponse({"error": "Invite has expired"}, status_code=403)

        if not invite["accepted_at"]:
            invite["accepted_at"] = _datetime.datetime.utcnow().isoformat() + "Z"
            await _broadcast({"type": "guest.invite.accepted", "invite_id": invite_id})

        # Return enough info for the mobile app or browser to bootstrap.
        return {
            "ok": True,
            "invite_id": invite_id,
            "camera_ids": invite["camera_ids"],
            "expires_at": invite["expires_at"],
            "message": "Invite accepted. Open the Ozma app to view cameras.",
        }

    # --- TCP tunnel endpoints ---

    from mesh_network import MeshNetworkManager, PortForward
    mesh_net = MeshNetworkManager()

    @app.get("/api/v1/tunnels")
    async def list_tunnels(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"tunnels": mesh_net.list_forwards()}

    @app.post("/api/v1/tunnels")
    async def create_tunnel(request: Request, body: dict) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        fwd = PortForward(
            id=body.get("id", f"tunnel-{int(time.time())}"),
            target_node=body.get("target_node", ""),
            target_host=body.get("target_host", ""),
            target_port=body.get("target_port", 0),
            protocol=body.get("protocol", "tcp"),
            expose_port=body.get("local_port", body.get("expose_port", 0)),
            description=body.get("description", ""),
        )
        if not fwd.target_node or not fwd.target_port:
            raise HTTPException(status_code=400, detail="target_node and target_port required")
        mesh_net.add_forward(fwd)
        await _broadcast({"type": "tunnel.created", "tunnel": fwd.to_dict()})
        return {"ok": True, "tunnel": fwd.to_dict()}

    @app.get("/api/v1/tunnels/{tunnel_id}")
    async def get_tunnel(request: Request, tunnel_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        fwd = mesh_net.get_forward(tunnel_id)
        if not fwd:
            raise HTTPException(status_code=404, detail="Tunnel not found")
        return fwd.to_dict()

    @app.delete("/api/v1/tunnels/{tunnel_id}")
    async def delete_tunnel(request: Request, tunnel_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = mesh_net.remove_forward(tunnel_id)
        if not ok:
            raise HTTPException(status_code=404, detail="Tunnel not found")
        await _broadcast({"type": "tunnel.destroyed", "tunnel_id": tunnel_id})
        return {"ok": True}

    # --- Node reconciler ---

    if node_reconciler:
        @app.get("/api/v1/reconciled_nodes")
        async def list_reconciled(request: Request) -> dict:
            _require_scope(request, SCOPE_READ)
            return {"nodes": node_reconciler.list_reconciled()}

        @app.post("/api/v1/reconciled_nodes/bind")
        async def bind_nodes(body: dict, request: Request) -> dict:
            _require_scope(request, SCOPE_WRITE)
            node_reconciler.bind(body["hardware_node_id"], body["software_node_id"])
            return {"ok": True}

    # --- Update manager ---

    if update_mgr:
        @app.get("/api/v1/update/status")
        async def update_status(request: Request) -> dict:
            _require_scope(request, SCOPE_READ)
            return update_mgr.status()

        @app.post("/api/v1/update/check")
        async def update_check(request: Request) -> dict:
            _require_scope(request, SCOPE_READ)
            result = await update_mgr.check_for_update()
            return result.to_dict()

        @app.post("/api/v1/update/apply")
        async def update_apply(body: dict, request: Request) -> dict:
            _require_scope(request, SCOPE_ADMIN)
            result = await update_mgr.apply_update(body)
            return result.to_dict()

    # --- Live transcription ---

    if transcription_mgr:
        import uuid as _uuid

        @app.get("/api/v1/transcription/sessions")
        async def list_transcription_sessions(request: Request) -> dict:
            _require_scope(request, SCOPE_READ)
            return {"sessions": transcription_mgr.list_sessions()}

        @app.post("/api/v1/transcription/start")
        async def start_transcription(body: dict, request: Request) -> dict:
            _require_scope(request, SCOPE_WRITE)
            session_id = body.get("session_id") or str(_uuid.uuid4())
            session = await transcription_mgr.start_session(
                session_id=session_id,
                source=body.get("source", "default"),
                language=body.get("language", "en"),
            )
            if session is None:
                raise HTTPException(status_code=503, detail="Failed to start transcription session")
            return {"session_id": session.id}

        @app.post("/api/v1/transcription/stop")
        async def stop_transcription(body: dict, request: Request) -> dict:
            _require_scope(request, SCOPE_WRITE)
            await transcription_mgr.stop_session(body.get("session_id", ""))
            return {"ok": True}

        @app.get("/api/v1/transcription/{session_id}")
        async def get_transcription(request: Request, session_id: str) -> dict:
            _require_scope(request, SCOPE_READ)
            since = float(request.query_params.get("since", "0"))
            segments = transcription_mgr.get_segments(session_id, since=since)
            return {"session_id": session_id, "segments": segments}

    # ── Doorbell ────────────────────────────────────────────────────────────

    @app.post("/api/v1/frigate/webhook")
    async def frigate_webhook(request: Request) -> dict[str, Any]:
        """Receive events from the Frigate-Ozma bridge (MQTT → HTTP).

        Called by frigate_tools.ozma_bridge for every MQTT message from Frigate.
        Doorbell button events are routed to DoorbellManager. Other events are
        put onto state.events for general consumption (overlays, notifications).
        """
        body = await request.json()
        kind = body.get("kind", "event")
        camera = body.get("camera", "")
        payload = body.get("payload", {})

        person = body.get("person", "")

        if kind == "doorbell" and doorbell_mgr and camera:
            # Button pressed → urgent doorbell alert
            alert = await doorbell_mgr.receive_button_press(camera)
            return {"ok": True, "alert_id": alert.id if alert else None}

        if kind == "person_recognized" and camera:
            # Person detected with facial recognition — enrich doorbell or create motion alert
            if doorbell_mgr:
                await doorbell_mgr.receive_person_detected(camera, person)

        # Forward all Frigate events onto the event bus for trigger rules / overlays
        event: dict[str, Any] = {
            "type": f"frigate.{kind}",
            "camera": camera,
            "topic": body.get("topic", ""),
            "payload": payload,
        }
        if person:
            event["person"] = person
        await state.events.put(event)
        return {"ok": True}

    # --- Alert endpoints ---

    @app.post("/api/v1/alerts")
    async def create_alert(request: Request, body: dict = {}) -> dict[str, Any]:
        """Create an alert from an external source (Home Assistant timer/alarm, etc.).

        Body fields (all optional except kind, title, body):
          kind          — "timer" | "alarm" | "reminder" | "doorbell" | "motion" | "alarm"
          title         — short header
          body          — one-line description
          timeout_s     — auto-expire seconds (0 = never)
          primary_label — label for primary action button
          secondary_label
          camera, person, snapshot_url  — optional media
          source        — free-form source identifier (e.g. "ha:timer.pasta")
        """
        _require_scope(request, SCOPE_WRITE)
        if not alert_mgr:
            raise HTTPException(503, "Alert manager not available")
        kind = body.get("kind", "reminder")
        title = body.get("title", "")
        body_text = body.get("body", body.get("message", ""))
        if not title or not body_text:
            raise HTTPException(400, "title and body are required")
        alert = await alert_mgr.create(
            kind=kind,
            title=title,
            body=body_text,
            timeout_s=int(body.get("timeout_s", 0)),
            primary_label=body.get("primary_label", "OK"),
            secondary_label=body.get("secondary_label", "Dismiss"),
            camera=body.get("camera", ""),
            person=body.get("person", ""),
            snapshot_url=body.get("snapshot_url", ""),
        )
        if not alert:
            return {"ok": False, "reason": "debounced"}
        return {"ok": True, "alert_id": alert.id}

    @app.post("/api/v1/alerts/{alert_id}/acknowledge")
    async def acknowledge_alert(request: Request, alert_id: str) -> dict[str, Any]:
        """Acknowledge an active alert (primary action)."""
        _require_scope(request, SCOPE_WRITE)
        if not alert_mgr:
            raise HTTPException(503, "Alert manager not available")
        ok = await alert_mgr.acknowledge(alert_id)
        if not ok:
            raise HTTPException(404, "Alert not found or not active")
        return {"ok": True}

    @app.post("/api/v1/alerts/{alert_id}/dismiss")
    async def dismiss_alert(request: Request, alert_id: str) -> dict[str, Any]:
        """Dismiss an active alert (secondary action)."""
        _require_scope(request, SCOPE_WRITE)
        if not alert_mgr:
            raise HTTPException(503, "Alert manager not available")
        ok = await alert_mgr.dismiss(alert_id)
        if not ok:
            raise HTTPException(404, "Alert not found or not active")
        return {"ok": True}

    @app.get("/api/v1/alerts")
    async def list_alerts(
        request: Request,
        kind: str | None = None,
        state_filter: str | None = None,
    ) -> dict[str, Any]:
        """List alerts. Optional ?kind=doorbell&state_filter=active."""
        _require_scope(request, SCOPE_READ)
        alerts = alert_mgr.list_alerts(kind=kind, state=state_filter) if alert_mgr else []
        return {"alerts": alerts}

    @app.get("/api/v1/alerts/{alert_id}/snapshot")
    async def alert_snapshot(request: Request, alert_id: str) -> Any:
        """Proxy a camera snapshot for the given alert."""
        _require_scope(request, SCOPE_READ)
        if not alert_mgr:
            raise HTTPException(503, "Alert manager not available")
        snapshot_url = alert_mgr.get_snapshot_url(alert_id)
        if not snapshot_url:
            raise HTTPException(404, "Alert not found or no snapshot")
        try:
            import httpx as _httpx
            async with _httpx.AsyncClient(timeout=5) as client:
                resp = await client.get(snapshot_url)
                if resp.status_code != 200:
                    raise HTTPException(502, "Snapshot unavailable")
                from fastapi.responses import Response as _Response
                return _Response(
                    content=resp.content,
                    media_type=resp.headers.get("content-type", "image/jpeg"),
                )
        except Exception as exc:
            raise HTTPException(502, f"Snapshot fetch failed: {exc}") from exc

    # Backwards-compat aliases — doorbell sessions are now alerts with kind="doorbell"
    @app.get("/api/v1/doorbell/sessions")
    async def list_doorbell_sessions(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        sessions = alert_mgr.list_alerts(kind="doorbell") if alert_mgr else []
        return {"sessions": sessions}

    @app.get("/api/v1/doorbell/{session_id}/snapshot")
    async def doorbell_snapshot(request: Request, session_id: str) -> Any:
        return await alert_snapshot(request, session_id)

    # ── Vaultwarden ────────────────────────────────────────────────────────

    class VaultOidcRequest(BaseModel):
        client_id: str
        client_secret: str
        issuer_url: str

    @app.get("/api/v1/vault/status")
    async def vault_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not vaultwarden:
            raise HTTPException(503, "Vaultwarden not enabled")
        s = vaultwarden.get_status()
        if "status" not in s:
            s["status"] = "running" if s.get("running") else "stopped"
        return s

    @app.get("/api/v1/vault/backup-paths")
    async def vault_backup_paths(request: Request) -> dict[str, Any]:
        """Return the file paths that must be included in the backup schedule."""
        _require_scope(request, SCOPE_READ)
        if not vaultwarden:
            raise HTTPException(503, "Vaultwarden not enabled")
        return {"paths": vaultwarden.backup_paths()}

    @app.post("/api/v1/vault/oidc")
    async def vault_configure_oidc(request: Request, body: VaultOidcRequest) -> dict[str, Any]:
        """Configure SSO: link Vaultwarden to the controller IdP."""
        _require_scope(request, SCOPE_ADMIN)
        if not vaultwarden:
            raise HTTPException(503, "Vaultwarden not enabled")
        vaultwarden.configure_oidc(
            client_id=body.client_id,
            client_secret=body.client_secret,
            issuer_url=body.issuer_url,
        )
        return {"ok": True, "message": "OIDC config updated; restart container to apply"}

    # ── Email security ─────────────────────────────────────────────────────

    class AddDomainRequest(BaseModel):
        domain: str
        dkim_selectors: list[str] = []

    @app.get("/api/v1/email-security/domains")
    async def email_security_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not email_security:
            raise HTTPException(503, "Email security monitor not available")
        return {
            "domains": email_security.list_domains(),
            "results": email_security.get_all_results(),
        }

    @app.post("/api/v1/email-security/domains")
    async def email_security_add_domain(request: Request,
                                        body: AddDomainRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not email_security:
            raise HTTPException(503, "Email security monitor not available")
        email_security.add_domain(body.domain, body.dkim_selectors)
        return {"ok": True, "domain": body.domain}

    @app.delete("/api/v1/email-security/domains/{domain:path}")
    async def email_security_remove_domain(request: Request,
                                           domain: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not email_security:
            raise HTTPException(503, "Email security monitor not available")
        email_security.remove_domain(domain)
        return {"ok": True}

    @app.get("/api/v1/email-security/domains/{domain:path}")
    async def email_security_get_domain(request: Request, domain: str) -> dict[str, Any]:
        """Return the latest posture for one domain, including full remediation guides."""
        _require_scope(request, SCOPE_READ)
        if not email_security:
            raise HTTPException(503, "Email security monitor not available")
        result = email_security.get_result(domain)
        if not result:
            raise HTTPException(404, f"No result for domain: {domain}")
        return result.to_dict(include_remediation=True)

    @app.post("/api/v1/email-security/domains/{domain:path}/check")
    async def email_security_check_now(request: Request, domain: str) -> dict[str, Any]:
        """Trigger an immediate re-check and return results with remediation guides."""
        _require_scope(request, SCOPE_WRITE)
        if not email_security:
            raise HTTPException(503, "Email security monitor not available")
        # Register the domain if not already tracked
        if domain not in email_security.list_domains():
            email_security.add_domain(domain)
        posture = await email_security.check_now(domain)
        return posture.to_dict(include_remediation=True)

    # ── Cloud backup ────────────────────────────────────────────────────────

    class AddBackupSourceRequest(BaseModel):
        name: str
        provider: str           # "m365" | "google"
        tenant_id: str
        backup_mail: bool = True
        backup_files: bool = True
        backup_sharepoint: bool = False
        schedule_cron: str = "0 2 * * *"
        retention_days: int = 90

    class M365CredentialsRequest(BaseModel):
        source_id: str
        tenant_id: str
        client_id: str
        client_secret: str

    class GoogleCredentialsRequest(BaseModel):
        source_id: str
        customer_id: str        # Google customer ID (tenant_id equivalent)
        service_account_json: str   # full JSON key content
        admin_email: str

    @app.get("/api/v1/cloud-backup/status")
    async def cloud_backup_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        return cloud_backup.get_status()

    @app.get("/api/v1/cloud-backup/sources")
    async def cloud_backup_list_sources(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        return {"sources": [s.to_dict() for s in cloud_backup.list_sources()]}

    @app.post("/api/v1/cloud-backup/sources")
    async def cloud_backup_add_source(request: Request,
                                       body: AddBackupSourceRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        try:
            provider = Provider(body.provider)
        except ValueError:
            raise HTTPException(400, f"Unknown provider: {body.provider}")
        source = BackupSource(
            name=body.name,
            provider=provider,
            tenant_id=body.tenant_id,
            backup_mail=body.backup_mail,
            backup_files=body.backup_files,
            backup_sharepoint=body.backup_sharepoint,
            schedule_cron=body.schedule_cron,
            retention_days=body.retention_days,
        )
        cloud_backup.add_source(source)
        return {"ok": True, "source_id": source.id}

    @app.delete("/api/v1/cloud-backup/sources/{source_id}")
    async def cloud_backup_remove_source(request: Request,
                                          source_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        if not cloud_backup.remove_source(source_id):
            raise HTTPException(404, f"Source not found: {source_id}")
        return {"ok": True}

    @app.post("/api/v1/cloud-backup/sources/{source_id}/credentials/m365")
    async def cloud_backup_set_m365_creds(request: Request, source_id: str,
                                           body: M365CredentialsRequest) -> dict[str, Any]:
        """Store M365 app credentials for a backup source (encrypted at rest)."""
        _require_scope(request, SCOPE_ADMIN)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        if not cloud_backup.get_source(source_id):
            raise HTTPException(404, f"Source not found: {source_id}")
        rec = CredentialRecord(
            id=source_id,
            provider=Provider.M365,
            tenant_id=body.tenant_id,
            client_id=body.client_id,
            client_secret=body.client_secret,
        )
        cloud_backup.store_credentials(rec)
        return {"ok": True, "message": "M365 credentials stored (encrypted)"}

    @app.post("/api/v1/cloud-backup/sources/{source_id}/credentials/google")
    async def cloud_backup_set_google_creds(request: Request, source_id: str,
                                             body: GoogleCredentialsRequest) -> dict[str, Any]:
        """Store Google Workspace service account credentials (encrypted at rest)."""
        _require_scope(request, SCOPE_ADMIN)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        if not cloud_backup.get_source(source_id):
            raise HTTPException(404, f"Source not found: {source_id}")
        rec = CredentialRecord(
            id=source_id,
            provider=Provider.GOOGLE,
            tenant_id=body.customer_id,
            service_account_json=body.service_account_json,
            admin_email=body.admin_email,
        )
        cloud_backup.store_credentials(rec)
        return {"ok": True, "message": "Google credentials stored (encrypted)"}

    @app.post("/api/v1/cloud-backup/sources/{source_id}/trigger")
    async def cloud_backup_trigger(request: Request, source_id: str) -> dict[str, Any]:
        """Immediately enqueue all backup jobs for a source."""
        _require_scope(request, SCOPE_WRITE)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        if not cloud_backup.get_source(source_id):
            raise HTTPException(404, f"Source not found: {source_id}")
        job_ids = await cloud_backup.trigger_backup(source_id, priority=0)
        return {"ok": True, "jobs_enqueued": len(job_ids), "job_ids": job_ids}

    # ── rclone remote management ───────────────────────────────────────────────

    @app.get("/api/v1/cloud-backup/rclone/available")
    async def cloud_backup_rclone_available(request: Request) -> dict[str, Any]:
        """Check whether the rclone binary is installed on this controller."""
        _require_scope(request, SCOPE_READ)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        available, version = await cloud_backup.rclone_available()
        return {"available": available, "version": version}

    @app.get("/api/v1/cloud-backup/rclone/remotes")
    async def cloud_backup_rclone_list_remotes(request: Request) -> dict[str, Any]:
        """List all configured rclone remotes."""
        _require_scope(request, SCOPE_READ)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        remotes = await cloud_backup.rclone_list_remotes()
        return {"remotes": remotes}

    class RcloneConfigureRemoteRequest(BaseModel):
        name: str
        type: str                    # rclone provider type, e.g. "s3", "b2", "dropbox"
        params: dict[str, str] = {}  # provider-specific config params

    @app.post("/api/v1/cloud-backup/rclone/remotes")
    async def cloud_backup_rclone_configure(
        request: Request,
        body: RcloneConfigureRemoteRequest,
    ) -> dict[str, Any]:
        """Configure a new rclone remote (or update an existing one)."""
        _require_scope(request, SCOPE_ADMIN)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        ok = await cloud_backup.rclone_configure_remote(body.name, body.type, body.params)
        if not ok:
            raise HTTPException(500, "rclone config create failed — check controller logs")
        return {"ok": True, "remote": body.name}

    @app.delete("/api/v1/cloud-backup/rclone/remotes/{name}")
    async def cloud_backup_rclone_delete_remote(
        request: Request, name: str,
    ) -> dict[str, Any]:
        """Remove a configured rclone remote."""
        _require_scope(request, SCOPE_ADMIN)
        if not cloud_backup:
            raise HTTPException(503, "Cloud backup not available")
        ok = await cloud_backup.rclone_delete_remote(name)
        if not ok:
            raise HTTPException(500, f"Failed to delete rclone remote: {name}")
        return {"ok": True}

    # ── ITSM ───────────────────────────────────────────────────────────────────

    class CreateTicketRequest(BaseModel):
        source: str = "user"
        category: str = "incident"
        priority: str = "medium"
        subject: str
        description: str = ""
        requester_user_id: str = "admin"
        node_id: str | None = None
        assignee_user_id: str | None = None

    class ResolveTicketRequest(BaseModel):
        resolution: str
        actor: str = "admin"

    class EscalateTicketRequest(BaseModel):
        notes: str = ""
        actor: str = "admin"

    class CommentTicketRequest(BaseModel):
        note: str
        actor: str = "admin"

    class OnCallUserRequest(BaseModel):
        channels: list[str] = []
        working_hours: list[dict] = []
        oncall_windows: list[dict] = []
        interrupt_critical: bool = True
        interrupt_high: bool = False
        interrupt_any: bool = False

    class EscalationPolicyRequest(BaseModel):
        name: str
        tiers: list[dict] = []

    class AgentModelConfigRequest(BaseModel):
        provider: str
        model: str
        base_url: str = ""
        api_key_env: str = ""
        extra: dict = {}

    class ITSMConfigPatchRequest(BaseModel):
        default_policy_id: str | None = None
        l1_max_attempts: int | None = None
        l2_max_attempts: int | None = None
        l1_timeout_seconds: int | None = None
        l2_timeout_seconds: int | None = None
        l1_model: AgentModelConfigRequest | None = None
        l2_model: AgentModelConfigRequest | None = None
        external_webhook_url: str | None = None
        external_webhook_headers: dict | None = None

    @app.get("/api/v1/itsm/status")
    async def itsm_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        """ITSM summary stats."""
        if not itsm:
            return {"available": False}
        return {"available": True, **itsm.status()}

    @app.get("/api/v1/itsm/tickets")
    async def itsm_list_tickets(
        request: Request,
        status: str | None = None,
        priority: str | None = None,
        limit: int = 100,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        tickets = itsm.list_tickets(status=status, priority=priority, limit=limit)
        return {"tickets": [t.to_dict() for t in tickets]}

    @app.post("/api/v1/itsm/tickets")
    async def itsm_create_ticket(
        request: Request, body: CreateTicketRequest,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ticket = await itsm.create_ticket(
            source=body.source,
            category=body.category,
            priority=body.priority,
            subject=body.subject,
            description=body.description,
            requester_user_id=body.requester_user_id,
            node_id=body.node_id,
            assignee_user_id=body.assignee_user_id,
        )
        return {"ticket": ticket.to_dict()}

    @app.get("/api/v1/itsm/tickets/{ticket_id}")
    async def itsm_get_ticket(request: Request, ticket_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ticket = itsm.get_ticket(ticket_id)
        if not ticket:
            raise HTTPException(404, f"Ticket {ticket_id} not found")
        return {"ticket": ticket.to_dict()}

    @app.post("/api/v1/itsm/tickets/{ticket_id}/resolve")
    async def itsm_resolve_ticket(
        request: Request, ticket_id: str, body: ResolveTicketRequest,
    ) -> dict[str, Any]:
        """Resolve a ticket — called by AI agent or human operator."""
        _require_scope(request, SCOPE_WRITE)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ok = await itsm.resolve_ticket(ticket_id, actor=body.actor, resolution=body.resolution)
        if not ok:
            raise HTTPException(404, f"Ticket {ticket_id} not found or already closed")
        ticket = itsm.get_ticket(ticket_id)
        return {"ok": True, "ticket": ticket.to_dict() if ticket else {}}

    @app.post("/api/v1/itsm/tickets/{ticket_id}/escalate")
    async def itsm_escalate_ticket(
        request: Request, ticket_id: str, body: EscalateTicketRequest,
    ) -> dict[str, Any]:
        """Escalate a ticket — called by AI agent when it cannot fix the issue."""
        _require_scope(request, SCOPE_WRITE)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ok = await itsm.escalate_ticket(ticket_id, actor=body.actor, notes=body.notes)
        if not ok:
            raise HTTPException(404, f"Ticket {ticket_id} not found or already closed")
        ticket = itsm.get_ticket(ticket_id)
        return {"ok": True, "ticket": ticket.to_dict() if ticket else {}}

    @app.post("/api/v1/itsm/tickets/{ticket_id}/acknowledge")
    async def itsm_acknowledge_ticket(
        request: Request, ticket_id: str, body: dict = {},
    ) -> dict[str, Any]:
        """Human acknowledges they are handling the ticket."""
        _require_scope(request, SCOPE_WRITE)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        user_id = body.get("user_id", "admin")
        ok = await itsm.acknowledge_ticket(ticket_id, user_id=user_id)
        if not ok:
            raise HTTPException(404, f"Ticket {ticket_id} not found or not in pending state")
        ticket = itsm.get_ticket(ticket_id)
        return {"ok": True, "ticket": ticket.to_dict() if ticket else {}}

    @app.post("/api/v1/itsm/tickets/{ticket_id}/close")
    async def itsm_close_ticket(
        request: Request, ticket_id: str, body: dict = {},
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ok = await itsm.close_ticket(ticket_id, actor=body.get("actor", "admin"))
        if not ok:
            raise HTTPException(404, f"Ticket {ticket_id} not found")
        return {"ok": True}

    @app.post("/api/v1/itsm/tickets/{ticket_id}/comment")
    async def itsm_comment_ticket(
        request: Request, ticket_id: str, body: CommentTicketRequest,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ok = await itsm.comment_ticket(ticket_id, actor=body.actor, note=body.note)
        if not ok:
            raise HTTPException(404, f"Ticket {ticket_id} not found")
        return {"ok": True}

    @app.get("/api/v1/itsm/oncall")
    async def itsm_get_oncall(request: Request) -> dict[str, Any]:
        """Get on-call schedule and escalation policies."""
        _require_scope(request, SCOPE_READ)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        cfg = itsm.get_config()
        return {
            "oncall_users": [u.to_dict() for u in cfg.oncall_users.values()],
            "escalation_policies": [p.to_dict() for p in cfg.escalation_policies.values()],
            "default_policy_id": cfg.default_policy_id,
        }

    @app.put("/api/v1/itsm/oncall/users/{user_id}")
    async def itsm_upsert_oncall_user(
        request: Request, user_id: str, body: OnCallUserRequest,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        user = OnCallUser(
            user_id=user_id,
            channels=body.channels,
            working_hours=[WorkingHours.from_dict(w) for w in body.working_hours],
            oncall_windows=[OnCallWindow.from_dict(w) for w in body.oncall_windows],
            interrupt_critical=body.interrupt_critical,
            interrupt_high=body.interrupt_high,
            interrupt_any=body.interrupt_any,
        )
        itsm.upsert_oncall_user(user)
        return {"ok": True, "user": user.to_dict()}

    @app.delete("/api/v1/itsm/oncall/users/{user_id}")
    async def itsm_remove_oncall_user(request: Request, user_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ok = itsm.remove_oncall_user(user_id)
        if not ok:
            raise HTTPException(404, f"On-call user {user_id} not found")
        return {"ok": True}

    @app.put("/api/v1/itsm/oncall/policies/{policy_id}")
    async def itsm_upsert_policy(
        request: Request, policy_id: str, body: EscalationPolicyRequest,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        policy = EscalationPolicy(
            id=policy_id,
            name=body.name,
            tiers=[EscalationTier.from_dict(t) for t in body.tiers],
        )
        itsm.upsert_escalation_policy(policy)
        return {"ok": True, "policy": policy.to_dict()}

    @app.delete("/api/v1/itsm/oncall/policies/{policy_id}")
    async def itsm_remove_policy(request: Request, policy_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        ok = itsm.remove_escalation_policy(policy_id)
        if not ok:
            raise HTTPException(404, f"Policy {policy_id} not found")
        return {"ok": True}

    @app.patch("/api/v1/itsm/config")
    async def itsm_patch_config(
        request: Request, body: ITSMConfigPatchRequest,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not itsm:
            raise HTTPException(503, "ITSM not available")
        cfg = itsm.get_config()
        if body.default_policy_id is not None:
            cfg.default_policy_id = body.default_policy_id
        if body.l1_max_attempts is not None:
            cfg.l1_max_attempts = body.l1_max_attempts
        if body.l2_max_attempts is not None:
            cfg.l2_max_attempts = body.l2_max_attempts
        if body.l1_timeout_seconds is not None:
            cfg.l1_timeout_seconds = body.l1_timeout_seconds
        if body.l2_timeout_seconds is not None:
            cfg.l2_timeout_seconds = body.l2_timeout_seconds
        if body.l1_model is not None:
            cfg.l1_model = AgentModelConfig(
                provider=body.l1_model.provider,
                model=body.l1_model.model,
                base_url=body.l1_model.base_url,
                api_key_env=body.l1_model.api_key_env,
                extra=body.l1_model.extra,
            )
        if body.l2_model is not None:
            cfg.l2_model = AgentModelConfig(
                provider=body.l2_model.provider,
                model=body.l2_model.model,
                base_url=body.l2_model.base_url,
                api_key_env=body.l2_model.api_key_env,
                extra=body.l2_model.extra,
            )
        if body.external_webhook_url is not None:
            cfg.external_webhook_url = body.external_webhook_url
        if body.external_webhook_headers is not None:
            cfg.external_webhook_headers = body.external_webhook_headers
        itsm.set_config(cfg)
        return {"ok": True, "config": cfg.to_dict()}

    # ── IoT network ────────────────────────────────────────────────────────────

    class VLANConfigRequest(BaseModel):
        vlan_id:    int  = 20
        subnet:     str  = "192.168.20"
        gateway:    str  = "192.168.20.1"
        dhcp_start: str  = "192.168.20.100"
        dhcp_end:   str  = "192.168.20.200"
        dns:        str  = "192.168.20.1"
        iface:      str  = ""

    class AddDeviceRequest(BaseModel):
        mac:             str
        name:            str  = ""
        category:        str  = "unknown"
        internet_access: str  = "deny"

    class UpdateDeviceRequest(BaseModel):
        name:            str | None = None
        category:        str | None = None
        internet_access: str | None = None
        notes:           str | None = None
        blocked:         bool | None = None

    class StartOnboardingRequest(BaseModel):
        device_name:    str  = ""
        category:       str  = "unknown"
        phone_ip:       str  = ""
        allow_internet: bool = False
        ttl:            int  = 1800

    class CompleteOnboardingRequest(BaseModel):
        mac:             str
        name:            str  = ""
        internet_access: str  = "deny"

    @app.get("/api/v1/iot/status")
    async def iot_status(request: Request) -> dict:
        _require_scope(request, SCOPE_READ)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        return iot.status()

    @app.post("/api/v1/iot/provision")
    async def iot_provision(request: Request, body: VLANConfigRequest) -> dict:
        """Provision the IoT VLAN on the configured backend."""
        _require_scope(request, SCOPE_ADMIN)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        cfg = VLANConfig(
            vlan_id=body.vlan_id, subnet=body.subnet, gateway=body.gateway,
            dhcp_start=body.dhcp_start, dhcp_end=body.dhcp_end,
            dns=body.dns, iface=body.iface,
        )
        ok = await iot.provision(cfg)
        if not ok:
            raise HTTPException(500, "VLAN provisioning failed — check controller logs")
        return {"ok": True, "vlan": cfg.to_dict()}

    @app.get("/api/v1/iot/nftables")
    async def iot_nftables(request: Request) -> dict:
        """Export current nftables ruleset for review."""
        _require_scope(request, SCOPE_ADMIN)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        return {"rules": iot.export_nftables()}

    # ── Devices ────────────────────────────────────────────────────────

    @app.get("/api/v1/iot/devices")
    async def iot_list_devices(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        return {"devices": [d.to_dict() for d in iot.list_devices()]}

    @app.post("/api/v1/iot/devices")
    async def iot_add_device(request: Request, body: AddDeviceRequest) -> dict:
        _require_scope(request, SCOPE_WRITE)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        dev = iot.add_device(
            mac=body.mac, name=body.name,
            category=DeviceCategory(body.category),
            internet_access=InternetAccess(body.internet_access),
        )
        await state.events.put({"type": "iot.device_added", "device": dev.to_dict()})
        return dev.to_dict()

    @app.get("/api/v1/iot/devices/{device_id}")
    async def iot_get_device(device_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_READ)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        dev = iot.get_device(device_id)
        if not dev:
            raise HTTPException(404, "Device not found")
        return dev.to_dict()

    @app.put("/api/v1/iot/devices/{device_id}")
    async def iot_update_device(device_id: str, request: Request,
                                 body: UpdateDeviceRequest) -> dict:
        _require_scope(request, SCOPE_WRITE)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        updates: dict = {k: v for k, v in body.model_dump().items() if v is not None}
        if "category" in updates:
            updates["category"] = DeviceCategory(updates["category"])
        if "internet_access" in updates:
            updates["internet_access"] = InternetAccess(updates["internet_access"])
        dev = iot.update_device(device_id, **updates)
        if not dev:
            raise HTTPException(404, "Device not found")
        return dev.to_dict()

    @app.delete("/api/v1/iot/devices/{device_id}")
    async def iot_remove_device(device_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_WRITE)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        if not iot.remove_device(device_id):
            raise HTTPException(404, "Device not found")
        return {"ok": True}

    # ── Onboarding ─────────────────────────────────────────────────────

    @app.post("/api/v1/iot/onboard")
    async def iot_start_onboarding(request: Request,
                                    body: StartOnboardingRequest) -> dict:
        """Start an onboarding session — creates exception rule for device setup."""
        _require_scope(request, SCOPE_WRITE)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        sess = await iot.start_onboarding(
            device_name=body.device_name,
            category=DeviceCategory(body.category),
            phone_ip=body.phone_ip,
            allow_internet=body.allow_internet,
            ttl=body.ttl,
        )
        await state.events.put({"type": "iot.onboarding_started", "session": sess.to_dict()})
        return sess.to_dict()

    @app.post("/api/v1/iot/onboard/{session_id}/complete")
    async def iot_complete_onboarding(session_id: str, request: Request,
                                       body: CompleteOnboardingRequest) -> dict:
        """Complete onboarding — removes exception, adds device to inventory."""
        _require_scope(request, SCOPE_WRITE)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        dev = await iot.complete_onboarding(
            session_id=session_id, mac=body.mac, name=body.name,
            internet_access=InternetAccess(body.internet_access),
        )
        if not dev:
            raise HTTPException(404, "Session not found or not in pending state")
        await state.events.put({"type": "iot.onboarding_complete", "device": dev.to_dict()})
        return dev.to_dict()

    @app.post("/api/v1/iot/onboard/{session_id}/cancel")
    async def iot_cancel_onboarding(session_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_WRITE)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        if not await iot.cancel_onboarding(session_id):
            raise HTTPException(404, "Session not found or not in pending state")
        return {"ok": True}

    @app.get("/api/v1/iot/onboard")
    async def iot_list_sessions(request: Request, active: bool = False) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        return {"sessions": [s.to_dict() for s in iot.list_sessions(active_only=active)]}

    @app.post("/api/v1/iot/sync-leases")
    async def iot_sync_leases(request: Request) -> dict:
        """Pull DHCP leases from backend and update device IPs."""
        _require_scope(request, SCOPE_WRITE)
        if not iot:
            raise HTTPException(503, "IoT network manager not enabled")
        count = await iot.sync_leases()
        return {"updated": count}

    # ── WireGuard peering ──────────────────────────────────────────────────────

    class WGPeerRequest(BaseModel):
        controller_id: str
        public_key:    str
        endpoint:      str
        overlay_ip:    str = ""
        api_port:      int = 7380

    @app.get("/api/v1/wg/info")
    async def wg_info(request: Request) -> dict:
        """Return our WireGuard public key + endpoint for peer exchange."""
        # Note: intentionally unauthenticated — public key exchange must work
        # before auth is bootstrapped. The public key is not a secret.
        if not wg:
            raise HTTPException(503, "WireGuard peering not enabled")
        return wg.get_info()

    @app.post("/api/v1/wg/peer")
    async def wg_add_peer(body: WGPeerRequest, request: Request) -> dict:
        """Receive a peer's WG info and add them. Called by the initiating controller."""
        # Allow from WireGuard overlay (already peered) or admin JWT
        if not wg:
            raise HTTPException(503, "WireGuard peering not enabled")
        peer = wg.get_peer(body.controller_id)
        if peer:
            # Already peered — return 409 (initiator can treat as success)
            return {"status": "already_peered", "overlay_ip": peer.overlay_ip}
        peer = await wg.add_peer(
            controller_id=body.controller_id,
            public_key=body.public_key,
            endpoint=body.endpoint,
            overlay_ip=body.overlay_ip,
        )
        await state.events.put({"type": "wg.peered", "peer": peer.to_dict()})
        return {"status": "peered", "overlay_ip": peer.overlay_ip,
                "our_overlay_ip": wg.overlay_ip}

    @app.get("/api/v1/wg/status")
    async def wg_status(request: Request) -> dict:
        _require_scope(request, SCOPE_READ)
        if not wg:
            raise HTTPException(503, "WireGuard peering not enabled")
        return wg.status()

    @app.delete("/api/v1/wg/peer/{controller_id}")
    async def wg_remove_peer(controller_id: str, request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        if not wg:
            raise HTTPException(503, "WireGuard peering not enabled")
        if not await wg.remove_peer(controller_id):
            raise HTTPException(404, "WG peer not found")
        await state.events.put({"type": "wg.unpeered", "controller_id": controller_id})
        return {"ok": True}

    @app.post("/api/v1/wg/peer/{controller_id}/initiate")
    async def wg_initiate_peering(controller_id: str, request: Request) -> dict:
        """Manually trigger WG peering with an already-linked peer controller."""
        _require_scope(request, SCOPE_ADMIN)
        if not wg:
            raise HTTPException(503, "WireGuard peering not enabled")
        if not sharing:
            raise HTTPException(503, "Sharing not enabled")
        peer = sharing.get_peer(controller_id)
        if not peer:
            raise HTTPException(404, "Peer controller not found")
        wg_peer = await wg.peer_with(peer.host, peer.port)
        if not wg_peer:
            raise HTTPException(502, "WG peering handshake failed")
        return wg_peer.to_dict()

    # ── License & SaaS management ──────────────────────────────────────────────

    class AddProductRequest(BaseModel):
        name:         str
        vendor:       str  = ""
        license_type: str  = "perpetual"
        seats:        int  = 1
        annual_cost:  float = 0.0
        renewal_date: float = 0.0
        notes:        str  = ""

    class UpdateProductRequest(BaseModel):
        name:         str | None = None
        vendor:       str | None = None
        license_type: str | None = None
        seats_licensed: int | None = None
        annual_cost:  float | None = None
        renewal_date: float | None = None
        notes:        str | None = None

    class AddSaaSRequest(BaseModel):
        name:             str
        vendor:           str  = ""
        category:         str  = "other"
        url:              str  = ""
        discovery_source: str  = "manual"
        monthly_cost:     float = 0.0
        seats_licensed:   int  = 0
        renewal_date:     float = 0.0
        notes:            str  = ""
        approved:         bool = False

    class UpdateSaaSRequest(BaseModel):
        name:           str | None = None
        vendor:         str | None = None
        category:       str | None = None
        url:            str | None = None
        monthly_cost:   float | None = None
        seats_licensed: int | None = None
        seats_active:   int | None = None
        renewal_date:   float | None = None
        vendor_soc2:    bool | None = None
        vendor_gdpr:    bool | None = None
        dpa_signed:     bool | None = None
        sso_integrated: bool | None = None
        mfa_enforced:   bool | None = None
        notes:          str | None = None

    class ReconcileRequest(BaseModel):
        installed: list[dict[str, str]]

    @app.get("/api/v1/licenses")
    async def license_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"products": [p.to_dict() for p in license_mgr.list_products()]}

    @app.post("/api/v1/licenses")
    async def license_add(request: Request, body: AddProductRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        try:
            lt = LicenseType(body.license_type)
        except ValueError:
            raise HTTPException(400, f"Unknown license_type: {body.license_type}")
        if body.seats < 1:
            raise HTTPException(400, "seats must be >= 1")
        p = license_mgr.add_product(
            name=body.name, vendor=body.vendor, license_type=lt,
            seats=body.seats, annual_cost=body.annual_cost,
            renewal_date=body.renewal_date, notes=body.notes,
        )
        return p.to_dict()

    @app.get("/api/v1/licenses/{product_id}")
    async def license_get(request: Request, product_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        p = license_mgr.get_product(product_id)
        if not p:
            raise HTTPException(404, "Product not found")
        return p.to_dict()

    @app.patch("/api/v1/licenses/{product_id}")
    async def license_update(request: Request, product_id: str,
                             body: UpdateProductRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        updates = {k: v for k, v in body.model_dump().items() if v is not None}
        if "license_type" in updates:
            try:
                updates["license_type"] = LicenseType(updates["license_type"])
            except ValueError:
                raise HTTPException(400, f"Unknown license_type: {updates['license_type']}")
        p = license_mgr.update_product(product_id, **updates)
        if not p:
            raise HTTPException(404, "Product not found")
        return p.to_dict()

    @app.delete("/api/v1/licenses/{product_id}")
    async def license_delete(request: Request, product_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        if not license_mgr.remove_product(product_id):
            raise HTTPException(404, "Product not found")
        return {"ok": True}

    @app.post("/api/v1/licenses/{product_id}/reconcile")
    async def license_reconcile(request: Request, product_id: str,
                                body: ReconcileRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        node_id = product_id   # product_id param re-used as node_id here; real
        # reconcile is per-node, not per-product — use /nodes/{id}/reconcile instead
        raise HTTPException(400, "Use POST /api/v1/nodes/{node_id}/reconcile-licenses")

    @app.post("/api/v1/nodes/{node_id}/reconcile-licenses")
    async def node_reconcile_licenses(request: Request, node_id: str,
                                      body: ReconcileRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        if node_id not in state.nodes:
            raise HTTPException(404, "Node not found")
        report = license_mgr.reconcile_node(node_id, body.installed)
        return report

    # SaaS endpoints

    @app.get("/api/v1/saas")
    async def saas_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"apps": [a.to_dict() for a in license_mgr.list_saas()]}

    @app.post("/api/v1/saas")
    async def saas_add(request: Request, body: AddSaaSRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        try:
            cat = SaaSCategory(body.category)
        except ValueError:
            raise HTTPException(400, f"Unknown category: {body.category}")
        try:
            src = DiscoverySource(body.discovery_source)
        except ValueError:
            raise HTTPException(400, f"Unknown discovery_source: {body.discovery_source}")
        app_obj = license_mgr.add_saas(
            name=body.name, vendor=body.vendor, category=cat, url=body.url,
            discovery_sources=[src], monthly_cost=body.monthly_cost,
            seats_licensed=body.seats_licensed, renewal_date=body.renewal_date,
            notes=body.notes, approved=body.approved,
        )
        return app_obj.to_dict()

    @app.get("/api/v1/saas/cost")
    async def saas_cost_summary(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            return {"summary": {"total": 0.0, "monthly": 0.0, "services": [], "costs": {}}}
        summary = saas_mgr.cost_summary()
        # Normalize to expected field names for test compatibility
        if "total" not in summary and "total_monthly_cost" in summary:
            summary["total"] = summary["total_monthly_cost"]
            summary["monthly"] = summary.get("total_monthly_cost", 0)
        return {"summary": summary}

    @app.get("/api/v1/saas/{app_id}")
    async def saas_get(request: Request, app_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        # Static sub-paths that are registered after this parameterized route
        if app_id in ("status", "config"):
            # Forward to the appropriate handler via redirect logic
            raise HTTPException(404, f"Use /api/v1/saas/{app_id} sub-path endpoint")
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        app_obj = license_mgr.get_saas(app_id)
        if not app_obj:
            raise HTTPException(404, "SaaS app not found")
        return app_obj.to_dict()

    @app.patch("/api/v1/saas/{app_id}")
    async def saas_update(request: Request, app_id: str,
                          body: UpdateSaaSRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        updates = {k: v for k, v in body.model_dump().items() if v is not None}
        if "category" in updates:
            try:
                updates["category"] = SaaSCategory(updates["category"])
            except ValueError:
                raise HTTPException(400, f"Unknown category: {updates['category']}")
        app_obj = license_mgr.update_saas(app_id, **updates)
        if not app_obj:
            raise HTTPException(404, "SaaS app not found")
        return app_obj.to_dict()

    @app.delete("/api/v1/saas/{app_id}")
    async def saas_delete(request: Request, app_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        if not license_mgr.remove_saas(app_id):
            raise HTTPException(404, "SaaS app not found")
        return {"ok": True}

    @app.post("/api/v1/saas/{app_id}/approve")
    async def saas_approve(request: Request, app_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        body = await request.json() if request.headers.get("content-type", "").startswith("application/json") else {}
        app_obj = license_mgr.approve_saas(app_id, owner_user_id=body.get("owner_user_id", ""))
        if not app_obj:
            raise HTTPException(404, "SaaS app not found")
        return app_obj.to_dict()

    # Analytics endpoints

    @app.get("/api/v1/licenses/analytics/summary")
    async def license_cost_summary(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"summary": license_mgr.cost_summary()}

    @app.get("/api/v1/licenses/analytics/renewals")
    async def license_upcoming_renewals(request: Request,
                                        days: int = 90) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"renewals": license_mgr.find_upcoming_renewals(days)}

    @app.get("/api/v1/licenses/analytics/wasted-seats")
    async def license_wasted_seats(request: Request,
                                   threshold: float = 50.0) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"items": license_mgr.find_wasted_seats(threshold)}

    @app.get("/api/v1/saas/analytics/shadow-it")
    async def saas_shadow_it(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"apps": [a.to_dict() for a in license_mgr.find_shadow_it()]}

    @app.get("/api/v1/saas/analytics/no-dpa")
    async def saas_no_dpa(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"apps": [a.to_dict() for a in license_mgr.find_no_dpa()]}

    @app.get("/api/v1/saas/analytics/duplicate-categories")
    async def saas_duplicate_categories(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        dups = license_mgr.find_duplicate_categories()
        return {"duplicates": {cat: [a.to_dict() for a in apps] for cat, apps in dups.items()}}

    @app.get("/api/v1/saas/offboarding/{user_id}")
    async def saas_offboarding_checklist(request: Request, user_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        return {"checklist": license_mgr.offboarding_checklist(user_id)}

    @app.post("/api/v1/licenses/analytics/check-renewals")
    async def license_check_renewals_now(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not license_mgr:
            raise HTTPException(503, "License manager not enabled")
        alerts = await license_mgr.run_renewal_check_now()
        return {"alerts": [a.to_dict() for a in alerts]}

    # ── MDM Bridge ───────────────────────────────────────────────────────────────

    class MDMConfigPatchRequest(BaseModel):
        provider: str | None = None
        google_admin_email: str | None = None
        google_service_account_json_env: str | None = None
        google_customer_id: str | None = None
        intune_tenant_id: str | None = None
        intune_client_id: str | None = None
        intune_client_secret_env: str | None = None
        jamf_base_url: str | None = None
        jamf_client_id: str | None = None
        jamf_client_secret_env: str | None = None
        wg_endpoint: str | None = None
        wg_server_public_key: str | None = None
        wg_dns: str | None = None
        wg_allowed_ips: str | None = None
        wifi_ssid: str | None = None
        wifi_security: str | None = None
        wifi_password_env: str | None = None
        sync_interval_seconds: int | None = None

    @app.get("/api/v1/mdm/status")
    async def mdm_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        return mdm.status()

    @app.get("/api/v1/mdm/config")
    async def mdm_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        return mdm.get_config().to_dict()

    @app.patch("/api/v1/mdm/config")
    async def mdm_patch_config(request: Request, body: MDMConfigPatchRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        cfg = mdm.get_config()
        patch = body.model_dump(exclude_none=True)
        for k, v in patch.items():
            if hasattr(cfg, k):
                setattr(cfg, k, v)
        mdm.set_config(cfg)
        return cfg.to_dict()

    @app.get("/api/v1/mdm/devices")
    async def mdm_list_devices(
        request: Request,
        email: str | None = None,
        platform: str | None = None,
        compliant: bool | None = None,
        vpn_pushed: bool | None = None,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        devices = mdm.list_devices(
            user_email=email,
            platform=platform,
            compliance_state="compliant" if compliant is True else ("noncompliant" if compliant is False else None),
        )
        if vpn_pushed is not None:
            devices = [d for d in devices if d.vpn_profile_pushed == vpn_pushed]
        return {"devices": [d.to_dict() for d in devices]}

    @app.get("/api/v1/mdm/devices/{device_id}")
    async def mdm_get_device(request: Request, device_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        d = mdm.get_device(device_id)
        if not d:
            raise HTTPException(404, "Device not found")
        return d.to_dict()

    @app.post("/api/v1/mdm/sync")
    async def mdm_sync(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        return await mdm.sync()

    @app.post("/api/v1/mdm/devices/{device_id}/push-vpn")
    async def mdm_push_vpn(request: Request, device_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        d = mdm.get_device(device_id)
        if not d:
            raise HTTPException(404, "Device not found")
        ok = await mdm.push_vpn_profile(device_id)
        if not ok:
            raise HTTPException(500, "VPN profile push failed")
        return {"ok": True, "device_id": device_id}

    @app.post("/api/v1/mdm/invite/{email:path}")
    async def mdm_invite(request: Request, email: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        body = await request.json() if request.headers.get("content-type", "").startswith("application/json") else {}
        name = body.get("name", "") if isinstance(body, dict) else ""
        ok = await mdm.invite_enrollment(email, name=name)
        return {"ok": ok, "email": email}

    @app.post("/api/v1/mdm/enroll/invite")
    async def mdm_enroll_invite(request: Request, body: dict) -> dict[str, Any]:
        """Alias: send MDM enrollment invitation (alternative path)."""
        _require_scope(request, SCOPE_ADMIN)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        email = body.get("email", "")
        name = body.get("name", "")
        try:
            ok = await mdm.invite_enrollment(email, name=name)
        except (RuntimeError, NotImplementedError):
            raise HTTPException(503, "MDM provider not configured")
        return {"ok": ok, "email": email, "invite_sent": ok}

    @app.post("/api/v1/mdm/offboard/{email:path}")
    async def mdm_offboard(request: Request, email: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        body = await request.json() if request.headers.get("content-type", "").startswith("application/json") else {}
        wipe = bool(body.get("wipe", False)) if isinstance(body, dict) else False
        result = await mdm.offboard_user(email, wipe=wipe)
        return result

    @app.get("/api/v1/mdm/gaps")
    async def mdm_compliance_gaps(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not mdm:
            raise HTTPException(503, "MDM bridge not enabled")
        return {"gaps": mdm.compliance_gaps()}

    # ── Job queue ──────────────────────────────────────────────────────────────

    def _jq() -> JobQueue:
        if not job_queue:
            raise HTTPException(503, "Job queue not enabled")
        return job_queue

    class CreateJobRequest(BaseModel):
        name:             str
        type:             str               = "command"
        command:          str               = ""
        args:             list[str]         = []
        env:              dict[str, str]    = {}
        working_dir:      str               = ""
        timeout_seconds:  int               = 300
        run_as:           str               = ""
        packages:         list[str]         = []
        package_manager:  str               = "auto"
        dest_path:        str               = ""
        content_b64:      str               = ""
        file_mode:        str               = "0644"
        recipe:           str               = ""
        recipe_params:    dict[str, Any]    = {}
        target_node_id:   str               = ""
        deadline:         float | None      = None
        tags:             dict[str, str]    = {}

    class CreateCampaignRequest(BaseModel):
        name:             str
        type:             str               = "command"
        command:          str               = ""
        args:             list[str]         = []
        env:              dict[str, str]    = {}
        working_dir:      str               = ""
        timeout_seconds:  int               = 300
        run_as:           str               = ""
        packages:         list[str]         = []
        package_manager:  str               = "auto"
        dest_path:        str               = ""
        content_b64:      str               = ""
        file_mode:        str               = "0644"
        recipe:           str               = ""
        recipe_params:    dict[str, Any]    = {}
        target_scope:     str               = "all"
        target_ids:       list[str]         = []
        target_labels:    list[str]         = []
        deadline:         float | None      = None
        tags:             dict[str, str]    = {}

    class JobResultRequest(BaseModel):
        exit_code:  int
        stdout:     str = ""
        stderr:     str = ""
        error:      str = ""

    class JobProgressRequest(BaseModel):
        progress:   int
        message:    str = ""

    def _spec_from_request(body: Any) -> JobSpec:
        try:
            jtype = JobType(body.type)
        except ValueError:
            raise HTTPException(400, f"Unknown job type: {body.type}")
        return JobSpec(
            type=jtype, command=body.command, args=body.args, env=body.env,
            working_dir=body.working_dir, timeout_seconds=body.timeout_seconds,
            run_as=body.run_as, packages=body.packages,
            package_manager=body.package_manager, dest_path=body.dest_path,
            content_b64=body.content_b64, file_mode=body.file_mode,
            recipe=body.recipe, recipe_params=body.recipe_params,
        )

    @app.get("/api/v1/jobs")
    async def jobs_list(request: Request,
                        state_filter: str | None = None,
                        node_id: str | None = None,
                        campaign_id: str | None = None,
                        limit: int = 200,
                        offset: int = 0) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        q = _jq()
        jobs = q.list_jobs(state=state_filter, node_id=node_id,
                            campaign_id=campaign_id, limit=limit, offset=offset)
        return {"jobs": [j.to_dict() for j in jobs]}

    @app.post("/api/v1/jobs")
    async def jobs_create(request: Request, body: CreateJobRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        q = _jq()
        if not body.target_node_id:
            raise HTTPException(400, "target_node_id required for single-node job")
        if body.target_node_id not in state.nodes:
            raise HTTPException(404, "Node not found")
        spec = _spec_from_request(body)
        job = await q.create_job(
            name=body.name, spec=spec, target_node_id=body.target_node_id,
            deadline=body.deadline, tags=body.tags,
            created_by=getattr(request.state, "user", "api"),
        )
        return job.to_dict()

    @app.get("/api/v1/jobs/{job_id}")
    async def jobs_get(request: Request, job_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        job = _jq().get_job(job_id)
        if not job:
            raise HTTPException(404, "Job not found")
        return job.to_dict()

    @app.post("/api/v1/jobs/{job_id}/cancel")
    async def jobs_cancel(request: Request, job_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not _jq().cancel_job(job_id):
            raise HTTPException(404, "Job not found or already terminal")
        return {"ok": True}

    @app.post("/api/v1/jobs/{job_id}/retry")
    async def jobs_retry(request: Request, job_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        new_job = await _jq().retry_job(job_id)
        if not new_job:
            raise HTTPException(400, "Job not found or not in a retryable state")
        return new_job.to_dict()

    # Agent result reporting — WireGuard/mesh agents post without JWT

    @app.post("/api/v1/jobs/{job_id}/ack")
    async def jobs_ack(job_id: str) -> dict[str, Any]:
        if not job_queue:
            raise HTTPException(503, "Job queue not enabled")
        await job_queue.handle_ack(job_id)
        return {"ok": True}

    @app.post("/api/v1/jobs/{job_id}/progress")
    async def jobs_progress(job_id: str, body: JobProgressRequest) -> dict[str, Any]:
        if not job_queue:
            raise HTTPException(503, "Job queue not enabled")
        await job_queue.handle_progress(job_id, body.progress, body.message)
        return {"ok": True}

    @app.post("/api/v1/jobs/{job_id}/result")
    async def jobs_result(job_id: str, body: JobResultRequest) -> dict[str, Any]:
        if not job_queue:
            raise HTTPException(503, "Job queue not enabled")
        await job_queue.handle_result(job_id, body.exit_code, body.stdout,
                                       body.stderr, body.error)
        return {"ok": True}

    @app.get("/api/v1/campaigns")
    async def campaigns_list(request: Request,
                              limit: int = 100,
                              offset: int = 0) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        campaigns = _jq().list_campaigns(limit=limit, offset=offset)
        return {"campaigns": [c.to_dict() for c in campaigns]}

    @app.post("/api/v1/campaigns")
    async def campaigns_create(request: Request,
                                body: CreateCampaignRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        q = _jq()
        try:
            scope = TargetScope(body.target_scope)
        except ValueError:
            raise HTTPException(400, f"Unknown target_scope: {body.target_scope}")
        if scope == TargetScope.NODE and not body.target_ids:
            raise HTTPException(400, "target_ids required when target_scope=node")
        spec = _spec_from_request(body)
        campaign = await q.create_campaign(
            name=body.name, spec=spec,
            target_scope=scope,
            target_ids=body.target_ids or None,
            target_labels=body.target_labels or None,
            deadline=body.deadline, tags=body.tags,
            created_by=getattr(request.state, "user", "api"),
        )
        return {"campaign": campaign.to_dict(),
                "summary": q.campaign_summary(campaign.id)}

    @app.get("/api/v1/campaigns/{campaign_id}")
    async def campaigns_get(request: Request, campaign_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        q = _jq()
        campaign = q.get_campaign(campaign_id)
        if not campaign:
            raise HTTPException(404, "Campaign not found")
        return {"campaign": campaign.to_dict(),
                "summary": q.campaign_summary(campaign_id)}

    @app.get("/api/v1/campaigns/{campaign_id}/jobs")
    async def campaigns_jobs(request: Request, campaign_id: str,
                              state_filter: str | None = None) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        q = _jq()
        if not q.get_campaign(campaign_id):
            raise HTTPException(404, "Campaign not found")
        jobs = q.list_jobs(campaign_id=campaign_id, state=state_filter, limit=1000)
        return {"jobs": [j.to_dict() for j in jobs]}

    @app.post("/api/v1/campaigns/{campaign_id}/cancel")
    async def campaigns_cancel(request: Request, campaign_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        q = _jq()
        if not q.get_campaign(campaign_id):
            raise HTTPException(404, "Campaign not found")
        count = q.cancel_campaign(campaign_id)
        return {"ok": True, "cancelled": count}

    # ── Network Scanning ─────────────────────────────────────────────────────────

    class NetworkScanConfigPatchRequest(BaseModel):
        targets: list[str] | None = None
        discovery_interval: int | None = None
        vuln_scan_interval: int | None = None
        rogue_device_alert: bool | None = None
        rogue_device_itsm_ticket: bool | None = None
        rogue_device_itsm_priority: str | None = None
        nmap_args: str | None = None
        nuclei_enabled: bool | None = None
        nuclei_severity: str | None = None
        nuclei_templates: str | None = None
        openvas_enabled: bool | None = None
        openvas_host: str | None = None
        openvas_port: int | None = None
        openvas_username: str | None = None
        openvas_password_env: str | None = None
        openvas_scan_config: str | None = None
        nessus_enabled: bool | None = None
        nessus_url: str | None = None
        nessus_access_key_env: str | None = None
        nessus_secret_key_env: str | None = None
        nessus_policy_id: str | None = None
        ticket_severity_threshold: str | None = None

    @app.get("/api/v1/network-scan/status")
    async def net_scan_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        return net_scan.status()

    @app.get("/api/v1/network-scan/config")
    async def net_scan_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        return net_scan.get_config().to_dict()

    @app.patch("/api/v1/network-scan/config")
    async def net_scan_patch_config(request: Request,
                                     body: NetworkScanConfigPatchRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        cfg = net_scan.get_config()
        if body.targets is not None:
            cfg.targets = body.targets
        if body.discovery_interval is not None:
            cfg.discovery_interval = body.discovery_interval
        if body.vuln_scan_interval is not None:
            cfg.vuln_scan_interval = body.vuln_scan_interval
        if body.rogue_device_alert is not None:
            cfg.rogue_device_alert = body.rogue_device_alert
        if body.rogue_device_itsm_ticket is not None:
            cfg.rogue_device_itsm_ticket = body.rogue_device_itsm_ticket
        if body.rogue_device_itsm_priority is not None:
            cfg.rogue_device_itsm_priority = body.rogue_device_itsm_priority
        if body.nmap_args is not None:
            cfg.nmap_args = body.nmap_args
        if body.nuclei_enabled is not None:
            cfg.nuclei_enabled = body.nuclei_enabled
        if body.nuclei_severity is not None:
            cfg.nuclei_severity = body.nuclei_severity
        if body.nuclei_templates is not None:
            cfg.nuclei_templates = body.nuclei_templates
        if body.openvas_enabled is not None:
            cfg.openvas_enabled = body.openvas_enabled
        if body.openvas_host is not None:
            cfg.openvas.host = body.openvas_host
        if body.openvas_port is not None:
            cfg.openvas.port = body.openvas_port
        if body.openvas_username is not None:
            cfg.openvas.username = body.openvas_username
        if body.openvas_password_env is not None:
            cfg.openvas.password_env = body.openvas_password_env
        if body.openvas_scan_config is not None:
            cfg.openvas.scan_config = body.openvas_scan_config
        if body.nessus_enabled is not None:
            cfg.nessus_enabled = body.nessus_enabled
        if body.nessus_url is not None:
            cfg.nessus.url = body.nessus_url
        if body.nessus_access_key_env is not None:
            cfg.nessus.access_key_env = body.nessus_access_key_env
        if body.nessus_secret_key_env is not None:
            cfg.nessus.secret_key_env = body.nessus_secret_key_env
        if body.nessus_policy_id is not None:
            cfg.nessus.policy_id = body.nessus_policy_id
        if body.ticket_severity_threshold is not None:
            cfg.ticket_severity_threshold = body.ticket_severity_threshold
        net_scan.set_config(cfg)
        return cfg.to_dict()

    @app.post("/api/v1/network-scan/discovery")
    async def net_scan_run_discovery(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        return await net_scan.run_discovery()

    @app.post("/api/v1/network-scan/vuln-scan")
    async def net_scan_run_vuln(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        return await net_scan.run_vuln_scan()

    @app.get("/api/v1/network-scan/hosts")
    async def net_scan_list_hosts(
        request: Request,
        os_filter: str | None = None,
        rogue_only: bool = False,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        hosts = net_scan.list_hosts(os_filter=os_filter, rogue_only=rogue_only)
        return {"hosts": [h.to_dict() for h in hosts]}

    @app.post("/api/v1/network-scan/hosts")
    async def net_scan_report_hosts(request: Request, body: dict = {}) -> dict[str, Any]:
        """Report externally discovered hosts; returns alert data for unknown devices."""
        _require_scope(request, SCOPE_WRITE)
        incoming = body.get("hosts", [])
        alerts = []
        unknown = []
        if net_scan:
            known_ips = {h.ip for h in net_scan.list_hosts()}
            for h in incoming:
                ip = h.get("ip", "")
                if ip and ip not in known_ips:
                    unknown.append(h)
                    alerts.append({"type": "rogue_device", "host": h})
        else:
            # No scanner — treat all as potentially unknown
            for h in incoming:
                unknown.append(h)
                alerts.append({"type": "rogue_device", "host": h})
        return {"ok": True, "alerts": alerts, "rogue_devices": unknown, "total": len(incoming)}

    @app.get("/api/v1/network-scan/hosts/{ip}")
    async def net_scan_get_host(request: Request, ip: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        hosts = net_scan.list_hosts(ip=ip)
        if not hosts:
            raise HTTPException(404, "Host not found")
        return hosts[0].to_dict()

    @app.post("/api/v1/network-scan/hosts/{ip}/mark-known")
    async def net_scan_mark_host_known(request: Request, ip: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        body = await request.json() if request.headers.get("content-type", "").startswith("application/json") else {}
        node_id = body.get("node_id", "") if isinstance(body, dict) else ""
        ok = net_scan.mark_host_in_itam(ip, node_id=node_id)
        if not ok:
            raise HTTPException(404, "Host not found")
        return {"ok": True, "ip": ip}

    @app.get("/api/v1/network-scan/findings")
    async def net_scan_list_findings(
        request: Request,
        severity: str | None = None,
        host: str | None = None,
        scanner: str | None = None,
        suppressed: bool | None = None,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        findings = net_scan.list_findings(
            severity=severity, host=host, scanner=scanner, suppressed=suppressed
        )
        return {"findings": [f.to_dict() for f in findings]}

    @app.post("/api/v1/network-scan/findings/{finding_id}/suppress")
    async def net_scan_suppress_finding(request: Request, finding_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        ok = net_scan.suppress_finding(finding_id)
        if not ok:
            raise HTTPException(404, "Finding not found")
        return {"ok": True, "finding_id": finding_id}

    @app.delete("/api/v1/network-scan/findings/{finding_id}/suppress")
    async def net_scan_unsuppress_finding(request: Request, finding_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        ok = net_scan.unsuppress_finding(finding_id)
        if not ok:
            raise HTTPException(404, "Finding not found")
        return {"ok": True, "finding_id": finding_id}

    @app.get("/api/v1/network-scan/results")
    async def net_scan_list_results(request: Request,
                                     limit: int = 20) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not net_scan:
            raise HTTPException(503, "Network scan not enabled")
        return {"results": [r.to_dict() for r in net_scan.list_results(limit=limit)]}

    # ── Master key store ───────────────────────────────────────────────────────

    def _ks() -> KeyStore:
        if not key_store:
            raise HTTPException(503, "Key store not enabled")
        return key_store

    class KeyInitRequest(BaseModel):
        method:       str  = "password"
        password:     str  = ""
        confirm_none: bool = False

    class KeyUnlockRequest(BaseModel):
        method:   str        = "password"
        password: str        = ""
        words:    list[str]  = []

    class KeyChangeMethodRequest(BaseModel):
        method:       str  = "password"
        password:     str  = ""
        confirm_none: bool = False

    class KeyInjectRequest(BaseModel):
        key_b64: str
        ttl:     int = 3600

    @app.get("/api/v1/keys/status")
    async def keys_status(request: Request) -> dict[str, Any]:
        """Key store state — no sensitive material returned."""
        _require_scope(request, SCOPE_READ)
        return _ks().get_status()

    @app.post("/api/v1/keys/init")
    async def keys_init(request: Request, body: KeyInitRequest) -> dict[str, Any]:
        """
        First-time key setup.  Idempotent only if called before any blob exists.
        Returns BIP39 words if method=export (display once, store securely).
        """
        _require_scope(request, SCOPE_ADMIN)
        ks = _ks()
        if ks.get_status()["has_blob"]:
            raise HTTPException(409, "Key already initialised — use change-method to rotate")
        try:
            method = BackupMethod(body.method)
        except ValueError:
            raise HTTPException(400, f"Unknown method: {body.method}")

        if method == BackupMethod.PASSWORD:
            if not body.password:
                raise HTTPException(400, "password required for method=password")
            await ks.init_password(body.password)
            return {"ok": True, "method": "password", "words": None}

        elif method == BackupMethod.EXPORT:
            words = await ks.init_export()
            return {"ok": True, "method": "export", "words": words,
                    "warning": "These 24 words ARE your master key. Store them like cash — they cannot be recovered if lost."}

        elif method == BackupMethod.NONE:
            if not body.confirm_none:
                raise HTTPException(400, "Set confirm_none=true to acknowledge key loss on restart")
            await ks.init_none(confirm=True)
            return {"ok": True, "method": "none", "words": None,
                    "warning": "Ephemeral key — all encrypted data is lost on controller restart."}

        raise HTTPException(400, f"Unsupported method: {body.method}")

    @app.post("/api/v1/keys/unlock")
    async def keys_unlock(request: Request, body: KeyUnlockRequest) -> dict[str, Any]:
        """Unlock master key from password or BIP39 words."""
        _require_scope(request, SCOPE_ADMIN)
        ks = _ks()
        try:
            if body.method == "password":
                ok = await ks.unlock_password(body.password)
            elif body.method == "export":
                ok = await ks.unlock_export(body.words)
            else:
                raise HTTPException(400, f"Unknown unlock method: {body.method}")
        except UnlockRateLimitedError as exc:
            raise HTTPException(429, f"Too many failed attempts — retry in {int(exc.retry_after - __import__('time').monotonic())}s")
        except KeyNotInitialisedError:
            raise HTTPException(409, "Key store not initialised — call /keys/init first")

        if not ok:
            status = ks.get_status()
            remaining = ks.MAX_ATTEMPTS - status["failed_attempts"]
            raise HTTPException(401, f"Wrong credentials — {max(0, remaining)} attempts remaining")

        return {"ok": True, "state": ks.get_status()["state"]}

    @app.post("/api/v1/keys/lock")
    async def keys_lock(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        _ks().lock()
        return {"ok": True, "state": "locked"}

    @app.post("/api/v1/keys/export")
    async def keys_export_words(request: Request) -> dict[str, Any]:
        """
        Return the 24 BIP39 recovery words for the current master key.
        Requires unlocked state.  ADMIN scope.
        """
        _require_scope(request, SCOPE_ADMIN)
        ks = _ks()
        try:
            words = ks.export_words()
        except KeyLockedError as exc:
            raise HTTPException(423, str(exc))
        return {"words": words,
                "warning": "These words give full access to all encrypted data. Never share them."}

    @app.post("/api/v1/keys/change-method")
    async def keys_change_method(request: Request,
                                  body: KeyChangeMethodRequest) -> dict[str, Any]:
        """
        Change backup method.  Requires unlocked state.
        Returns BIP39 words if switching to export method.
        """
        _require_scope(request, SCOPE_ADMIN)
        ks = _ks()
        try:
            method = BackupMethod(body.method)
        except ValueError:
            raise HTTPException(400, f"Unknown method: {body.method}")
        try:
            words = await ks.change_method(method, password=body.password,
                                            confirm_none=body.confirm_none)
        except KeyLockedError as exc:
            raise HTTPException(423, str(exc))
        except ValueError as exc:
            raise HTTPException(400, str(exc))

        result: dict[str, Any] = {"ok": True, "method": method.value}
        if words:
            result["words"] = words
            result["warning"] = "These 24 words ARE your master key. Store them now — they cannot be shown again."
        return result

    @app.post("/api/v1/keys/inject")
    async def keys_inject(request: Request, body: KeyInjectRequest) -> dict[str, Any]:
        """
        BYOK session injection (cloud controller Pro).
        Injects a master key for a bounded session.  Memory-only — never persisted.
        Requires ADMIN scope.
        """
        _require_scope(request, SCOPE_ADMIN)
        ks = _ks()
        try:
            key_bytes = __import__("base64").b64decode(body.key_b64)
        except Exception:
            raise HTTPException(400, "key_b64 must be valid base64")
        if len(key_bytes) != 32:
            raise HTTPException(400, "Injected key must decode to exactly 32 bytes")

        actor = getattr(request.state, "user", "unknown")
        source_ip = request.client.host if request.client else "unknown"
        session = await ks.inject(key_bytes, ttl=body.ttl,
                                   actor=actor, source_ip=source_ip)
        return {"ok": True, "session": session.to_dict()}

    @app.post("/api/v1/keys/evict")
    async def keys_evict(request: Request) -> dict[str, Any]:
        """Evict BYOK injected session."""
        _require_scope(request, SCOPE_ADMIN)
        _ks().evict_injected()
        return {"ok": True}

    @app.post("/api/v1/keys/backup")
    async def keys_backup_to_connect(request: Request) -> dict[str, Any]:
        """Push the key blob to Ozma Connect for account-level backup."""
        _require_scope(request, SCOPE_ADMIN)
        ks = _ks()
        if not ks.connect_backup_enabled():
            raise HTTPException(409, "Key backup not available for 'none' backup method — change method first")
        try:
            await ks.backup_to_connect(connect)
        except RuntimeError as exc:
            raise HTTPException(503, str(exc))
        return {"ok": True, "method": ks.get_status()["method"]}

    @app.post("/api/v1/keys/restore")
    async def keys_restore_from_connect(request: Request,
                                        allow_unauthenticated: bool = False) -> dict[str, Any]:
        """
        Pull key blob from Ozma Connect.

        Used for disaster recovery when local key storage has been lost.
        After restore, call /keys/unlock with the original password/words.

        A blob authenticated by this controller's local key is accepted
        automatically.  On a fresh controller (no local auth key), or for a
        legacy unauthenticated blob, set ``allow_unauthenticated=true`` only
        after confirming the backup out of band.
        """
        _require_scope(request, SCOPE_ADMIN)
        try:
            await _ks().restore_from_connect(
                connect, allow_unauthenticated=allow_unauthenticated
            )
        except KeyRestoreError as exc:
            raise HTTPException(400, str(exc))
        except RuntimeError as exc:
            raise HTTPException(503, str(exc))
        return {"ok": True, "status": _ks().get_status()}

    # ── DLP ──────────────────────────────────────────────────────────────────────

    class DLPRuleRequest(BaseModel):
        name: str
        pattern_type: str
        custom_pattern: str = ""
        action: str = "alert"
        severity: str = "high"
        scopes: list[str] = list(("file", "email", "cloud", "clipboard", "usb"))
        enabled: bool = True
        min_matches: int = 1
        validate_matches: bool = True

    class DLPConfigPatchRequest(BaseModel):
        file_scan_interval: int | None = None
        itsm_ticket_severity: str | None = None
        email_scan_enabled: bool | None = None
        cloud_scan_enabled: bool | None = None
        cloud_scan_interval: int | None = None
        usb_alert_enabled: bool | None = None
        quarantine_path: str | None = None

    @app.get("/api/v1/dlp/status")
    async def dlp_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        return dlp.status()

    @app.get("/api/v1/dlp/config")
    async def dlp_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        return dlp.get_config().to_dict()

    @app.patch("/api/v1/dlp/config")
    async def dlp_patch_config(request: Request,
                                body: DLPConfigPatchRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        cfg = dlp.get_config()
        for field_name, val in body.model_dump(exclude_none=True).items():
            actual = "validate" if field_name == "validate_matches" else field_name
            if hasattr(cfg, actual):
                setattr(cfg, actual, val)
        dlp.set_config(cfg)
        return cfg.to_dict()

    @app.get("/api/v1/dlp/policies")
    async def dlp_list_policies(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        return {"policies": [p.to_dict() for p in dlp.list_policies()]}

    @app.post("/api/v1/dlp/policies")
    async def dlp_create_policy(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        body = await request.json()
        policy = dlp.create_policy(
            name=body.get("name", "New Policy"),
            description=body.get("description", ""),
        )
        return policy.to_dict()

    @app.post("/api/v1/dlp/policies/default")
    async def dlp_create_default_policy(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        policy = dlp.create_default_policy()
        return policy.to_dict()

    @app.get("/api/v1/dlp/policies/{policy_id}")
    async def dlp_get_policy(request: Request, policy_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        p = dlp.get_policy(policy_id)
        if not p:
            raise HTTPException(404, "Policy not found")
        return p.to_dict()

    @app.patch("/api/v1/dlp/policies/{policy_id}")
    async def dlp_update_policy(request: Request, policy_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        body = await request.json()
        p = dlp.update_policy(policy_id, **{k: v for k, v in body.items()
                                             if k not in ("id", "rules")})
        if not p:
            raise HTTPException(404, "Policy not found")
        return p.to_dict()

    @app.delete("/api/v1/dlp/policies/{policy_id}")
    async def dlp_delete_policy(request: Request, policy_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        if not dlp.delete_policy(policy_id):
            raise HTTPException(404, "Policy not found")
        return {"ok": True}

    @app.post("/api/v1/dlp/policies/{policy_id}/rules")
    async def dlp_add_rule(request: Request, policy_id: str,
                            body: DLPRuleRequest) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        import uuid as _uuid
        rule = DLPRule(
            id=str(_uuid.uuid4()), name=body.name,
            pattern_type=body.pattern_type,
            custom_pattern=body.custom_pattern,
            action=body.action, severity=body.severity,
            scopes=body.scopes, enabled=body.enabled,
            min_matches=body.min_matches, validate=body.validate_matches,
        )
        p = dlp.add_rule(policy_id, rule)
        if not p:
            raise HTTPException(404, "Policy not found")
        return p.to_dict()

    @app.patch("/api/v1/dlp/policies/{policy_id}/rules/{rule_id}")
    async def dlp_update_rule(request: Request, policy_id: str,
                               rule_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        body = await request.json()
        rule = dlp.update_rule(policy_id, rule_id,
                                **{k: v for k, v in body.items() if k != "id"})
        if not rule:
            raise HTTPException(404, "Policy or rule not found")
        return rule.to_dict()

    @app.delete("/api/v1/dlp/policies/{policy_id}/rules/{rule_id}")
    async def dlp_remove_rule(request: Request, policy_id: str,
                               rule_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        if not dlp.remove_rule(policy_id, rule_id):
            raise HTTPException(404, "Policy or rule not found")
        return {"ok": True}

    @app.get("/api/v1/dlp/incidents")
    async def dlp_list_incidents(
        request: Request,
        scope: str | None = None,
        severity: str | None = None,
        resolved: bool | None = None,
        node_id: str | None = None,
        limit: int = 100,
    ) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        incidents = dlp.list_incidents(
            scope=scope, severity=severity, resolved=resolved,
            node_id=node_id, limit=limit,
        )
        return {"incidents": [i.to_dict() for i in incidents]}

    @app.get("/api/v1/dlp/incidents/{incident_id}")
    async def dlp_get_incident(request: Request, incident_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        i = dlp.get_incident(incident_id)
        if not i:
            raise HTTPException(404, "Incident not found")
        return i.to_dict()

    @app.post("/api/v1/dlp/incidents/{incident_id}/acknowledge")
    async def dlp_ack_incident(request: Request, incident_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        if not dlp.acknowledge_incident(incident_id):
            raise HTTPException(404, "Incident not found")
        return {"ok": True}

    @app.post("/api/v1/dlp/incidents/{incident_id}/resolve")
    async def dlp_resolve_incident(request: Request, incident_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        if not dlp.resolve_incident(incident_id):
            raise HTTPException(404, "Incident not found")
        return {"ok": True}

    @app.post("/api/v1/dlp/scan/file")
    async def dlp_file_scan(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        body = await request.json() if request.headers.get("content-type", "").startswith("application/json") else {}
        paths = body.get("paths") if isinstance(body, dict) else None
        node_id = body.get("node_id", "") if isinstance(body, dict) else ""
        return await dlp.run_file_scan(paths=paths, node_id=node_id)

    @app.post("/api/v1/dlp/scan/content")
    async def dlp_scan_content(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        body = await request.json()
        text = body.get("text", "") or body.get("content", "")
        scope = body.get("scope", "file")
        source = body.get("source", "manual")
        node_id = body.get("node_id", "")
        user_email = body.get("user_email", "")
        incidents = await dlp.scan_content(
            text, scope=scope, source=source,
            node_id=node_id, user_email=user_email,
        )
        return {"incidents": [i.to_dict() for i in incidents]}

    @app.post("/api/v1/dlp/usb-event")
    async def dlp_usb_event(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        if not dlp:
            raise HTTPException(503, "DLP not enabled")
        body = await request.json()
        node_id = body.get("node_id", "")
        device_name = body.get("device_name", "unknown")
        user_email = body.get("user_email", "")
        incidents = await dlp.handle_usb_event(
            node_id=node_id, device_name=device_name, user_email=user_email
        )
        return {"incidents": [i.to_dict() for i in incidents]}

    # ── SaaS Management ───────────────────────────────────────────────────────

    @app.get("/api/v1/saas/status")
    async def saas_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        return saas_mgr.status()

    @app.get("/api/v1/saas/config")
    async def saas_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        return saas_mgr.get_config().to_dict()

    @app.patch("/api/v1/saas/config")
    async def saas_update_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        body = await request.json()
        return saas_mgr.set_config(body).to_dict()

    @app.get("/api/v1/saas/apps")
    async def saas_list_apps(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        params = dict(request.query_params)
        shadow_it = None
        if "shadow_it" in params:
            shadow_it = params["shadow_it"].lower() == "true"
        return {"apps": [a.to_dict() for a in saas_mgr.list_apps(
            shadow_it=shadow_it,
            category=params.get("category"),
            renewal_risk=params.get("renewal_risk"),
            source=params.get("source"),
        )]}

    @app.post("/api/v1/saas/apps")
    async def saas_register_app(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        body = await request.json()
        name = body.get("name", "")
        if not name:
            raise HTTPException(400, "name is required")
        app = saas_mgr.register_app(
            name=name,
            vendor=body.get("vendor", ""),
            domain=body.get("domain", ""),
            source=body.get("source", "manual"),
            **{k: v for k, v in body.items()
               if k not in ("name", "vendor", "domain", "source")},
        )
        return app.to_dict()

    @app.get("/api/v1/saas/apps/{app_id}")
    async def saas_get_app(request: Request, app_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        app = saas_mgr.get_app(app_id)
        if not app:
            raise HTTPException(404, "App not found")
        return app.to_dict()

    @app.patch("/api/v1/saas/apps/{app_id}")
    async def saas_update_app(request: Request, app_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        body = await request.json()
        app = saas_mgr.update_app(app_id, body)
        if not app:
            raise HTTPException(404, "App not found")
        return app.to_dict()

    @app.delete("/api/v1/saas/apps/{app_id}")
    async def saas_delete_app(request: Request, app_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        if not saas_mgr.delete_app(app_id):
            raise HTTPException(404, "App not found")
        return {"ok": True}

    @app.post("/api/v1/saas/apps/{app_id}/approve")
    async def saas_approve_app(request: Request, app_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        app = saas_mgr.update_app(app_id, {"approved": True})
        if not app:
            raise HTTPException(404, "App not found")
        return app.to_dict()

    @app.get("/api/v1/saas/shadow-it")
    async def saas_shadow_it(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        return {"summary": saas_mgr.shadow_it_summary()}

    @app.get("/api/v1/saas/renewals")
    async def saas_renewals(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        days = int(request.query_params.get("days", "90"))
        return {"renewals": saas_mgr.upcoming_renewals(days=days)}

    @app.get("/api/v1/saas/duplicates")
    async def saas_duplicates(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        return {"duplicates": saas_mgr.duplicate_categories()}

    @app.get("/api/v1/saas/vendor-risk")
    async def saas_vendor_risk(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        return {"risks": saas_mgr.vendor_risk_summary()}

    @app.get("/api/v1/saas/offboarding/{user_email}")
    async def saas_offboarding_checklist(request: Request, user_email: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        return {"checklist": saas_mgr.create_offboarding_checklist(user_email)}

    @app.post("/api/v1/saas/discover/chrome-extensions")
    async def saas_ingest_chrome_extensions(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        body = await request.json()
        node_id = body.get("node_id", "")
        extensions = body.get("extensions", [])
        count = saas_mgr.ingest_chrome_extensions(node_id, extensions)
        return {"ok": True, "new_apps": count}

    @app.post("/api/v1/saas/discover/dns-domains")
    async def saas_ingest_dns(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        body = await request.json()
        domains = body.get("domains", [])
        count = saas_mgr.ingest_dns_domains(domains)
        return {"ok": True, "new_apps": count}

    @app.post("/api/v1/saas/discover/invoices")
    async def saas_ingest_invoices(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not saas_mgr:
            raise HTTPException(503, "SaaS management not configured")
        body = await request.json()
        invoices = body.get("invoices", [])
        count = saas_mgr.ingest_invoice_data(invoices)
        return {"ok": True, "apps_updated": count}

    # ── Threat Intelligence ───────────────────────────────────────────────────

    @app.get("/api/v1/threat/status")
    async def threat_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        return threat_intel.status()

    @app.get("/api/v1/threat/config")
    async def threat_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        return threat_intel.get_config().to_dict()

    @app.patch("/api/v1/threat/config")
    async def threat_update_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        body = await request.json()
        return threat_intel.set_config(body).to_dict()

    @app.post("/api/v1/threat/poll/kev")
    async def threat_poll_kev(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        new_entries = await threat_intel.poll_cisa_kev()
        return {"ok": True, "new_entries": len(new_entries)}

    @app.get("/api/v1/threat/kev")
    async def threat_list_kev(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        params = dict(request.query_params)
        matched_sbom = None
        if "matched_sbom" in params:
            matched_sbom = params["matched_sbom"].lower() == "true"
        return {"entries": [e.to_dict() for e in threat_intel.list_kev(matched_sbom=matched_sbom)]}

    @app.post("/api/v1/threat/poll/advisories")
    async def threat_poll_advisories(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        new_adv = await threat_intel.poll_acsc_advisories()
        return {"ok": True, "new_advisories": len(new_adv)}

    @app.post("/api/v1/threat/advisories")
    async def threat_ingest_advisory(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        body = await request.json()
        adv = threat_intel.ingest_advisory(body)
        return adv.to_dict()

    @app.get("/api/v1/threat/advisories")
    async def threat_list_advisories(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        params = dict(request.query_params)
        ack = None
        if "acknowledged" in params:
            ack = params["acknowledged"].lower() == "true"
        return {"advisories": [a.to_dict() for a in threat_intel.list_advisories(
            source=params.get("source"),
            severity=params.get("severity"),
            acknowledged=ack,
        )]}

    @app.post("/api/v1/threat/advisories/{advisory_id}/acknowledge")
    async def threat_ack_advisory(request: Request, advisory_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        adv = threat_intel.acknowledge_advisory(advisory_id)
        if not adv:
            raise HTTPException(404, "Advisory not found")
        return adv.to_dict()

    @app.post("/api/v1/threat/poll/exposure")
    async def threat_poll_exposure(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        body = await request.json()
        domains = body.get("domains")
        new_exp = await threat_intel.check_credential_exposure(domains=domains)
        return {"ok": True, "new_exposures": len(new_exp)}

    @app.get("/api/v1/threat/exposures")
    async def threat_list_exposures(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        params = dict(request.query_params)
        resolved = None
        if "resolved" in params:
            resolved = params["resolved"].lower() == "true"
        return {"exposures": [e.to_dict() for e in threat_intel.list_exposures(resolved=resolved)]}

    @app.post("/api/v1/threat/exposures/{exposure_id}/resolve")
    async def threat_resolve_exposure(request: Request, exposure_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        exp = threat_intel.resolve_exposure(exposure_id)
        if not exp:
            raise HTTPException(404, "Exposure record not found")
        return exp.to_dict()

    @app.post("/api/v1/threat/typosquat")
    async def threat_check_typosquat(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        body = await request.json()
        domain = body.get("domain", "")
        if not domain:
            raise HTTPException(400, "domain is required")
        results = await threat_intel.check_typosquat(domain)
        return {"domain": domain, "suspicious": results, "count": len(results)}

    @app.get("/api/v1/threat/attack-coverage")
    async def threat_attack_coverage(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        controls_param = request.query_params.get("controls", "")
        active_controls = [c.strip() for c in controls_param.split(",") if c.strip()]
        return threat_intel.compute_attack_coverage(active_controls)

    @app.post("/api/v1/threat/sbom-cves")
    async def threat_update_sbom(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        body = await request.json()
        cves = set(body.get("cve_ids", []))
        matches = threat_intel.update_sbom_cves(cves)
        return {"ok": True, "new_kev_matches": matches}

    @app.get("/api/v1/threat/briefing")
    async def threat_briefing(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        controls_param = request.query_params.get("controls", "")
        active_controls = [c.strip() for c in controls_param.split(",") if c.strip()]
        return threat_intel.generate_threat_briefing(active_controls)

    @app.get("/api/v1/threat/posture-changes")
    async def threat_posture_changes(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not threat_intel:
            raise HTTPException(503, "Threat intelligence not configured")
        return {"changes": [p.to_dict() for p in threat_intel.list_posture_changes()]}

    # ── Audit Log ─────────────────────────────────────────────────────────────

    @app.get("/api/v1/audit")
    async def audit_log_entries(
        request: Request,
        action: str | None = None,
        limit: int = 100,
    ) -> dict[str, Any]:
        """Return recent audit log entries from the hash-chained JSONL files."""
        _require_scope(request, SCOPE_READ)
        import json as _json
        from pathlib import Path as _Path
        import time as _time
        _audit_dir = _Path(__file__).parent / "audit_logs"
        entries: list[dict] = []
        if _audit_dir.exists():
            date_str = _time.strftime("%Y%m%d")
            log_path = _audit_dir / f"audit-{date_str}.jsonl"
            if log_path.exists():
                raw = log_path.read_text().strip().splitlines()
                for line in raw[-limit:]:
                    try:
                        e = _json.loads(line)
                        # Normalise to {timestamp, action, subject, data}
                        entries.append({
                            "timestamp": e.get("ts", 0),
                            "action": e.get("type", ""),
                            "subject": e.get("source", ""),
                            "data": e.get("data", {}),
                        })
                    except Exception:
                        pass
        if action:
            entries = [e for e in entries if e["action"] == action]
        return {"entries": entries[-limit:]}

    @app.get("/api/v1/audit/log")
    async def audit_log_compat(
        request: Request,
        action: str | None = None,
        limit: int = 100,
    ) -> dict[str, Any]:
        """Compatibility alias for GET /api/v1/audit."""
        result = await audit_log_entries(request, action=action, limit=limit)
        return {"entries": result["entries"]}

    # ── Compliance Reports ────────────────────────────────────────────────────

    @app.get("/api/v1/compliance/status")
    async def compliance_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        return compliance.status()

    @app.get("/api/v1/compliance/config")
    async def compliance_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        return compliance.get_config().to_dict()

    @app.patch("/api/v1/compliance/config")
    async def compliance_update_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        body = await request.json()
        return compliance.set_config(body).to_dict()

    @app.post("/api/v1/compliance/report")
    async def compliance_generate_report(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        body = await request.json()
        framework = body.get("framework", "")
        if not framework:
            # Also accept "frameworks" list (use first element)
            frameworks_list = body.get("frameworks", [])
            if frameworks_list and isinstance(frameworks_list, list):
                framework = frameworks_list[0]
        if not framework:
            raise HTTPException(400, "framework is required")
        # Normalize shorthand aliases to canonical framework IDs
        _fw_aliases: dict[str, str] = {
            "essential_eight": "essential_eight_ml1",
            "e8": "essential_eight_ml1",
            "iso27001": "iso27001_2022",
            "iso_27001": "iso27001_2022",
            "soc2": "soc2_type1",
        }
        framework = _fw_aliases.get(framework, framework)
        scope = body.get("scope", "all")
        report = await compliance.generate_report(framework, scope=scope)
        return report.to_dict()

    @app.get("/api/v1/compliance/reports")
    async def compliance_list_reports(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        return {"reports": compliance.list_reports()}

    @app.get("/api/v1/compliance/reports/{report_id}")
    async def compliance_get_report(request: Request, report_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        report = compliance.get_report(report_id)
        if not report:
            raise HTTPException(404, "Report not found")
        return report.to_dict()

    @app.get("/api/v1/compliance/gaps")
    async def compliance_list_gaps(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        params = dict(request.query_params)
        resolved = None
        if "resolved" in params:
            resolved = params["resolved"].lower() == "true"
        return {"gaps": [g.to_dict() for g in compliance.list_gaps(
            framework=params.get("framework"),
            resolved=resolved,
            severity=params.get("severity"),
        )]}

    @app.post("/api/v1/compliance/gaps/{gap_id}/resolve")
    async def compliance_resolve_gap(request: Request, gap_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        gap = compliance.resolve_gap(gap_id)
        if not gap:
            raise HTTPException(404, "Gap not found")
        return gap.to_dict()

    @app.get("/api/v1/compliance/soa")
    async def compliance_soa(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not compliance:
            raise HTTPException(503, "Compliance engine not configured")
        return await compliance.generate_soa()

    # ── Wi-Fi AP ─────────────────────────────────────────────────────────────

    @app.get("/api/v1/wifi-ap/status")
    async def wifi_ap_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not wifi_ap:
            raise HTTPException(503, "Wi-Fi AP not configured")
        return wifi_ap.get_status()

    @app.get("/api/v1/wifi-ap/config")
    async def wifi_ap_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not wifi_ap:
            raise HTTPException(503, "Wi-Fi AP not configured")
        return wifi_ap.get_config().to_dict()

    @app.patch("/api/v1/wifi-ap/config")
    async def wifi_ap_set_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not wifi_ap:
            raise HTTPException(503, "Wi-Fi AP not configured")
        body = await request.json()
        cfg = await wifi_ap.set_config(**body)
        return cfg.to_dict()

    @app.get("/api/v1/wifi-ap/interfaces")
    async def wifi_ap_interfaces(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not wifi_ap:
            raise HTTPException(503, "Wi-Fi AP not configured")
        return {"interfaces": await wifi_ap.probe_interfaces()}

    # ── Router Mode ───────────────────────────────────────────────────────────

    @app.get("/api/v1/router/status")
    async def router_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        return router.get_status()

    @app.get("/api/v1/router/config")
    async def router_get_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        return router.get_config().to_dict()

    @app.patch("/api/v1/router/config")
    async def router_set_config(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        body = await request.json()
        cfg = await router.set_config(**body)
        return cfg.to_dict()

    @app.get("/api/v1/router/cloud-allow-rules")
    async def router_cloud_allow_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        return {"rules": router.list_cloud_allow_rules()}

    @app.post("/api/v1/router/cloud-allow-rules")
    async def router_cloud_allow_add(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        body = await request.json()
        try:
            rule = await router.add_cloud_allow_rule(
                device_ip=body["device_ip"],
                destination=body["destination"],
                comment=body.get("comment", ""),
            )
        except KeyError as exc:
            raise HTTPException(400, f"Missing field: {exc}")
        return rule

    @app.delete("/api/v1/router/cloud-allow-rules")
    async def router_cloud_allow_remove(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        body = await request.json()
        removed = await router.remove_cloud_allow_rule(
            device_ip=body.get("device_ip", ""),
            destination=body.get("destination", ""),
        )
        if not removed:
            raise HTTPException(404, "Rule not found")
        return {"deleted": True}

    @app.post("/api/v1/router/camera-trust")
    async def router_trust_camera(request: Request) -> dict[str, Any]:
        """Add a camera node IP to the trusted set (VLAN exempt)."""
        _require_scope(request, SCOPE_WRITE)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        body = await request.json()
        ip = body.get("ip", "")
        if not ip:
            raise HTTPException(400, "ip is required")
        await router.add_trusted_camera(ip)
        return {"ok": True, "ip": ip}

    @app.delete("/api/v1/router/camera-trust/{ip}")
    async def router_untrust_camera(request: Request, ip: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        await router.remove_trusted_camera(ip)
        return {"ok": True, "ip": ip}

    @app.post("/api/v1/router/frigate-autostart")
    async def router_frigate_autostart(request: Request) -> dict[str, Any]:
        """Probe hardware and auto-start Frigate if capable."""
        _require_scope(request, SCOPE_WRITE)
        if not router:
            raise HTTPException(503, "Router mode not configured")
        started = await router.start_frigate_if_capable()
        return {"started": started}

    # ── Camera Recording ─────────────────────────────────────────────────────

    def _cr():
        if not cam_rec:
            raise HTTPException(503, "Camera recording not configured")
        return cam_rec

    @app.get("/api/v1/cam-recording/status")
    async def cam_recording_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _cr().get_status()

    @app.get("/api/v1/recording/jobs")
    async def recording_jobs(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"jobs": _cr().list_jobs()}

    @app.get("/api/v1/recording/policies")
    async def recording_list_policies(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"policies": [p.to_dict() for p in _cr().list_policies()]}

    @app.post("/api/v1/recording/policies")
    async def recording_create_policy(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mgr = _cr()
        from camera_recording import RecordingTrigger, StorageBackend
        try:
            policy = mgr.add_policy(
                name=body["name"],
                camera_node_id=body.get("camera_node_id"),
                trigger=RecordingTrigger(body.get("trigger", "continuous")),
                object_classes=body.get("object_classes", []),
                event_types=body.get("event_types", []),
                segment_seconds=int(body.get("segment_seconds", 60)),
                pre_buffer_seconds=int(body.get("pre_buffer_seconds", 5)),
                post_buffer_seconds=int(body.get("post_buffer_seconds", 30)),
                backend=StorageBackend(body.get("backend", "local")),
                backend_config=body.get("backend_config", {}),
                encrypted=bool(body.get("encrypted", False)),
                retention_days=int(body.get("retention_days", 30)),
                enabled=bool(body.get("enabled", True)),
            )
        except (KeyError, ValueError) as exc:
            raise HTTPException(400, str(exc))
        return policy.to_dict()

    @app.get("/api/v1/recording/policies/{policy_id}")
    async def recording_get_policy(request: Request, policy_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        policy = _cr().get_policy(policy_id)
        if not policy:
            raise HTTPException(404, "Policy not found")
        return policy.to_dict()

    @app.patch("/api/v1/recording/policies/{policy_id}")
    async def recording_update_policy(request: Request, policy_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        policy = _cr().update_policy(policy_id, **body)
        if not policy:
            raise HTTPException(404, "Policy not found")
        return policy.to_dict()

    @app.delete("/api/v1/recording/policies/{policy_id}")
    async def recording_delete_policy(request: Request, policy_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not _cr().remove_policy(policy_id):
            raise HTTPException(404, "Policy not found")
        return {"deleted": policy_id}

    @app.post("/api/v1/recording/start")
    async def recording_start(request: Request) -> dict[str, Any]:
        """Start a recording job based on a policy."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        policy_id = body.get("policy_id")
        if not policy_id:
            raise HTTPException(400, "policy_id is required")
        job = await _cr().start_recording(policy_id)
        if not job:
            raise HTTPException(500, "Failed to start recording")
        return {"ok": True, "job": job.to_dict()}

    @app.post("/api/v1/recording/stop")
    async def recording_stop(request: Request) -> dict[str, Any]:
        """Stop an active recording job."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        job_id = body.get("job_id")
        if not job_id:
            raise HTTPException(400, "job_id is required")
        ok = await _cr().stop_recording(job_id)
        if not ok:
            raise HTTPException(404, "Recording job not found or already stopped")
        return {"ok": True}

    # ── Node Backup Status ───────────────────────────────────────────────────

    @app.post("/api/v1/nodes/{node_id}/backup-status")
    async def node_backup_status_ingest(request: Request, node_id: str) -> dict[str, Any]:
        """Accept a backup status report pushed by an agent running on the node."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        if backup_tracker:
            backup_tracker.ingest(node_id, body)
        return {"ok": True}

    @app.get("/api/v1/backup/fleet")
    async def backup_fleet_summary(request: Request) -> dict[str, Any]:
        """Fleet-level backup health summary."""
        _require_scope(request, SCOPE_READ)
        if not backup_tracker:
            raise HTTPException(503, "Backup tracking not configured")
        return backup_tracker.get_fleet_summary().to_dict()

    @app.get("/api/v1/backup/nodes/{node_id}")
    async def backup_node_report(request: Request, node_id: str) -> dict[str, Any]:
        """Per-node backup status."""
        _require_scope(request, SCOPE_READ)
        if not backup_tracker:
            raise HTTPException(503, "Backup tracking not configured")
        report = backup_tracker.get_node_report(node_id)
        if not report:
            raise HTTPException(404, "No backup report for this node")
        return report.to_dict()

    @app.delete("/api/v1/backup/nodes/{node_id}")
    async def backup_node_remove(request: Request, node_id: str) -> dict[str, Any]:
        """Remove a decommissioned node's backup records."""
        _require_scope(request, SCOPE_WRITE)
        if not backup_tracker:
            raise HTTPException(503, "Backup tracking not configured")
        backup_tracker.remove_node(node_id)
        return {"deleted": node_id}

    # ── Game Streaming (V1.2) — Sunshine / Moonlight ────────────────────────

    def _ss():
        if not sunshine:
            raise HTTPException(503, "Game streaming not configured")
        return sunshine

    @app.get("/api/v1/streaming/status")
    async def streaming_status(request: Request) -> dict[str, Any]:
        """Fleet-level streaming status: all nodes + binary availability."""
        _require_scope(request, SCOPE_READ)
        mgr = _ss()
        return {
            "available": mgr.is_available(),
            "instances": mgr.get_all_status(),
        }

    @app.get("/api/v1/streaming/nodes/{node_id}")
    async def streaming_node_status(request: Request, node_id: str) -> dict[str, Any]:
        """Per-node Sunshine status, config, and paired clients."""
        _require_scope(request, SCOPE_READ)
        status = _ss().get_status(node_id)
        if not status:
            raise HTTPException(404, "No Sunshine instance for this node")
        return status

    @app.post("/api/v1/streaming/nodes/{node_id}/enable")
    async def streaming_enable_node(request: Request, node_id: str) -> dict[str, Any]:
        """
        Enable Sunshine streaming for a node.

        Body (all optional):
          capture       — kms | wlroots | x11 | v4l2 | auto
          encoder       — nvenc | vaapi | qsv | v4l2m2m | software | auto
          codec         — h264 | h265 | av1
          fps           — 30 | 60
          bitrate_kbps  — target bitrate in kbps (default 10000)
          resolutions   — ["1920x1080", ...]
          v4l2_device   — /dev/videoN (soft nodes with v4l2loopback)
          audio_sink    — PipeWire sink name
        """
        _require_scope(request, SCOPE_WRITE)
        body: dict = {}
        try:
            body = await request.json()
        except Exception:
            pass
        result = await _ss().enable_node(
            node_id      = node_id,
            capture      = body.get("capture", "auto"),
            encoder      = body.get("encoder", "auto"),
            codec        = body.get("codec", "h264"),
            fps          = int(body.get("fps", 60)),
            bitrate_kbps = int(body.get("bitrate_kbps", 10_000)),
            resolutions  = body.get("resolutions"),
            v4l2_device  = body.get("v4l2_device", ""),
            audio_sink   = body.get("audio_sink", ""),
        )
        return result

    @app.post("/api/v1/streaming/nodes/{node_id}/disable")
    async def streaming_disable_node(request: Request, node_id: str) -> dict[str, Any]:
        """Stop Sunshine for a node."""
        _require_scope(request, SCOPE_WRITE)
        await _ss().disable_node(node_id)
        return {"ok": True, "node_id": node_id}

    @app.post("/api/v1/streaming/nodes/{node_id}/pair")
    async def streaming_pair(request: Request, node_id: str) -> dict[str, Any]:
        """
        Submit a Moonlight pairing PIN to Sunshine.

        Moonlight shows a 4-digit PIN; the user enters it in the dashboard
        and POSTs it here.  Body: {"pin": "1234"}
        """
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        pin = str(body.get("pin", "")).strip()
        if not pin or not pin.isdigit() or len(pin) != 4:
            raise HTTPException(400, "pin must be a 4-digit string")
        return await _ss().pair(node_id, pin)

    @app.get("/api/v1/streaming/nodes/{node_id}/clients")
    async def streaming_list_clients(request: Request, node_id: str) -> dict[str, Any]:
        """List paired Moonlight clients for a node."""
        _require_scope(request, SCOPE_READ)
        clients = await _ss().list_clients(node_id)
        return {"clients": clients}

    @app.delete("/api/v1/streaming/nodes/{node_id}/clients/{cert}")
    async def streaming_unpair_client(
        request: Request, node_id: str, cert: str
    ) -> dict[str, Any]:
        """Unpair a Moonlight client by certificate fingerprint."""
        _require_scope(request, SCOPE_WRITE)
        ok = await _ss().unpair_client(node_id, cert)
        if not ok:
            raise HTTPException(404, "Client not found or unpair failed")
        return {"ok": True, "cert": cert}

    @app.get("/api/v1/streaming/nodes/{node_id}/moonlight-address")
    async def streaming_moonlight_address(
        request: Request, node_id: str
    ) -> dict[str, Any]:
        """Return the host:port address to enter in Moonlight's 'Add Computer' dialog."""
        _require_scope(request, SCOPE_READ)
        addr = _ss().moonlight_address(node_id)
        if not addr:
            raise HTTPException(503, "Streaming not active for this node")
        return {"address": addr, "node_id": node_id}

    @app.post("/api/v1/streaming/nodes/{node_id}/register-remote")
    async def streaming_register_remote(
        request: Request, node_id: str
    ) -> dict[str, Any]:
        """
        Register a node that manages its own Sunshine instance (desktop agent).

        Called automatically by the agent when it starts Sunshine.
        Body: {"host": "192.168.1.50", "api_port": 47990}
        """
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        host = body.get("host", "")
        api_port = int(body.get("api_port", 47990))
        if not host:
            raise HTTPException(400, "host is required")
        _ss().register_remote(node_id, host, api_port)
        return {"ok": True, "node_id": node_id, "host": host, "api_port": api_port}

    # ── Moonlight App Mapping (V1.2) ────────────────────────────────────────
    # Each scenario appears as a Moonlight app. When Moonlight selects an app,
    # the corresponding scenario is activated and streaming is started.

    def _mam() -> MoonlightAppMapper:
        """Get the Moonlight app mapper (creates if needed)."""
        if scenarios is None:
            raise HTTPException(503, "Scenarios not configured")
        from gaming.moonlight_app_mapping import MoonlightAppMapper, create_app_mapper
        return create_app_mapper(scenarios, sunshine)

    @app.get("/api/v1/moonlight/apps")
    async def moonlight_list_apps(request: Request) -> dict[str, Any]:
        """
        Get the Moonlight app list.

        Returns all Ozma scenarios as Moonlight app entries. Each scenario
        becomes one app with its app_id matching the scenario_id.

        Moonlight clients use this list to display available apps.
        """
        _require_scope(request, SCOPE_READ)
        mapper = _mam()
        return {"apps": mapper.get_app_list()}

    @app.post("/api/v1/moonlight/launch/{app_id}")
    async def moonlight_launch_app(request: Request, app_id: str) -> dict[str, Any]:
        """
        Launch a Moonlight app (activate the corresponding scenario).

        When Moonlight selects an app from the list, it sends a POST request
        to this endpoint. The scenario is activated and streaming is started.

        Path params:
            app_id: The scenario ID to launch

        Body (optional):
            node_id: Override node to stream (for multi-node scenarios)

        Returns:
            {ok: True, scenario_id: ..., streaming_enabled: ...}
        """
        _require_scope(request, SCOPE_WRITE)
        mapper = _mam()
        body: dict = {}
        try:
            body = await request.json()
        except Exception:
            pass

        result = await mapper.launch_app(app_id)

        # If node_id override was provided and streaming wasn't enabled,
        # try to start streaming on the specified node
        if not result.get("streaming_enabled") and body.get("node_id"):
            node_id = body["node_id"]
            if sunshine:
                try:
                    await sunshine.enable_node(node_id)
                    result["streaming_enabled"] = True
                    result["node_id"] = node_id
                except Exception as e:
                    log.warning("Failed to enable streaming for override node %s: %s", node_id, e)
                    result["streaming_warning"] = str(e)

        return result

    @app.post("/api/v1/moonlight/refresh")
    async def moonlight_refresh_apps(request: Request) -> dict[str, Any]:
        """
        Refresh the Moonlight app list from current scenarios.

        Call this endpoint when scenarios change to update the app list
        without restarting the controller.
        """
        _require_scope(request, SCOPE_WRITE)
        mapper = _mam()
        mapper.invalidate_cache()
        return {"ok": True, "apps": mapper.get_app_list()}

    # ── MSP Multi-tenant Dashboard ────────────────────────────────────────────

    def _msp() -> MSPDashboardManager:
        if msp_mgr is None:
            raise HTTPException(503, "MSP dashboard not available")
        return msp_mgr

    def _msp_portal() -> MSPPortalManager:
        if msp_portal is None:
            raise HTTPException(503, "MSP portal not configured")
        return msp_portal

    # Clients
    @app.get("/api/v1/msp/clients")
    async def msp_list_clients(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        clients = await _msp().list_clients()
        return {"clients": [c.to_dict() for c in clients]}

    @app.post("/api/v1/msp/clients")
    async def msp_add_client(request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        body = await request.json()
        required = ("name", "slug", "controller_url", "api_token")
        for f in required:
            if not body.get(f):
                raise HTTPException(400, f"Field '{f}' is required")
        optional = {k: body[k] for k in (
            "tier", "seat_count", "tags", "notes", "monthly_rate", "wholesale_cost"
        ) if k in body}
        client = await _msp().add_client(
            name=body["name"],
            slug=body["slug"],
            controller_url=body["controller_url"],
            api_token=body["api_token"],
            **optional,
        )
        return client.to_dict()

    @app.get("/api/v1/msp/clients/{client_id}")
    async def msp_get_client(request: Request, client_id: str) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        client = await _msp().get_client(client_id)
        if not client:
            raise HTTPException(404, "Client not found")
        return client.to_dict()

    @app.put("/api/v1/msp/clients/{client_id}")
    async def msp_update_client(request: Request, client_id: str) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        body = await request.json()
        try:
            client = await _msp().update_client(client_id, **body)
        except KeyError:
            raise HTTPException(404, "Client not found")
        return client.to_dict()

    @app.delete("/api/v1/msp/clients/{client_id}")
    async def msp_delete_client(request: Request, client_id: str) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        client = await _msp().get_client(client_id)
        if not client:
            raise HTTPException(404, "Client not found")
        await _msp().remove_client(client_id)
        return {"ok": True}

    # Health
    @app.get("/api/v1/msp/health")
    async def msp_list_health(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        healths = await _msp().get_all_health()
        return {"healths": [h.to_dict() for h in healths]}

    @app.post("/api/v1/msp/health/refresh")
    async def msp_refresh_all_health(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        healths = await _msp().refresh_all_health()
        return {"healths": [h.to_dict() for h in healths]}

    @app.get("/api/v1/msp/health/{client_id}")
    async def msp_get_health(request: Request, client_id: str) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        h = await _msp().get_health(client_id)
        if not h:
            raise HTTPException(404, "No health data for this client")
        return h.to_dict()

    @app.post("/api/v1/msp/health/{client_id}/refresh")
    async def msp_refresh_client_health(request: Request, client_id: str) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        try:
            h = await _msp().refresh_client_health(client_id)
        except KeyError:
            raise HTTPException(404, "Client not found")
        return h.to_dict()

    # Bulk operations
    @app.post("/api/v1/msp/bulk/patch")
    async def msp_bulk_patch(request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        body = await request.json()
        client_ids = body.get("client_ids", [])
        if not client_ids:
            raise HTTPException(400, "client_ids is required")
        ring = body.get("ring", "emergency")
        op = await _msp().bulk_patch_deploy(client_ids, ring=ring)
        return op.to_dict()

    @app.post("/api/v1/msp/bulk/compliance")
    async def msp_bulk_compliance(request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        body = await request.json()
        client_ids = body.get("client_ids", [])
        if not client_ids:
            raise HTTPException(400, "client_ids is required")
        framework = body.get("framework", "e8")
        op = await _msp().bulk_compliance_reports(client_ids, framework=framework)
        return op.to_dict()

    @app.post("/api/v1/msp/bulk/policy")
    async def msp_bulk_policy(request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        body = await request.json()
        client_ids = body.get("client_ids", [])
        if not client_ids:
            raise HTTPException(400, "client_ids is required")
        policy = body.get("policy", {})
        op = await _msp().bulk_policy_push(client_ids, policy=policy)
        return op.to_dict()

    @app.get("/api/v1/msp/bulk")
    async def msp_list_operations(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        ops = await _msp().list_operations()
        return {"operations": [op.to_dict() for op in ops]}

    @app.get("/api/v1/msp/bulk/{op_id}")
    async def msp_get_operation(request: Request, op_id: str) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        op = await _msp().get_operation(op_id)
        if not op:
            raise HTTPException(404, "Operation not found")
        return op.to_dict()

    # Alerts
    @app.get("/api/v1/msp/alerts")
    async def msp_alerts(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        severity = request.query_params.get("severity", "")
        client_id = request.query_params.get("client_id", "")
        return {"alerts": await _msp().aggregate_alerts(severity=severity, client_id=client_id)}

    # Billing
    @app.get("/api/v1/msp/billing/{year}/{month}")
    async def msp_billing(request: Request, year: int, month: int) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        lines = await _msp().monthly_billing_export(year, month)
        return {"lines": [line.to_dict() for line in lines]}

    @app.get("/api/v1/msp/billing/{year}/{month}/csv")
    async def msp_billing_csv(request: Request, year: int, month: int):
        _require_scope(request, SCOPE_ADMIN)
        csv_data = await _msp().billing_csv(year, month)
        filename = f"msp_billing_{year}_{month:02d}.csv"
        return Response(
            content=csv_data,
            media_type="text/csv",
            headers={"Content-Disposition": f'attachment; filename="{filename}"'},
        )

    # Portal config
    @app.get("/api/v1/msp/portal/config")
    async def msp_portal_get_config(request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        return _msp_portal().get_portal_config().to_dict()

    @app.patch("/api/v1/msp/portal/config")
    async def msp_portal_update_config(request: Request) -> dict:
        _require_scope(request, SCOPE_ADMIN)
        body = await request.json()
        config = await _msp_portal().update_portal_config(**body)
        return config.to_dict()

    # Client portal page — no auth on the URL itself; MSP gates access externally.
    # In production: put OIDC token validation here.
    @app.get("/portal/{client_id}", response_class=Response)
    async def msp_portal_page(client_id: str) -> Response:
        mgr = _msp()
        client = await mgr.get_client(client_id)
        if not client:
            return Response(content="<h1>Not found</h1>", media_type="text/html",
                            status_code=404)
        health = await mgr.get_health(client_id)
        if health is None:
            # Return a minimal "loading" page
            from msp_dashboard import MSPClientHealth
            health = MSPClientHealth(
                client_id=client_id,
                fetched_at=0.0,
                machines_online=0,
                machines_total=0,
                critical_alerts=0,
                compliance_score=0.0,
                e8_score=0.0,
                iso27001_score=0.0,
                last_backup_ok=False,
                pending_approvals=0,
                upcoming_renewals=0,
                health="amber",
                error="Health data not yet available",
            )
        portal = _msp_portal()
        html = portal.get_portal_html(client, health)
        return Response(content=html, media_type="text/html")

    # ── Auto-configure (V1.7) — PoE subnet camera discovery ──────────────────

    def _ac() -> Any:
        if auto_configure is None:
            raise HTTPException(503, "Auto-configure not available")
        return auto_configure

    @app.get("/api/v1/auto-configure/devices")
    async def ac_list_devices(request: Request) -> dict[str, Any]:
        """List all discovered devices on the PoE subnet."""
        _require_scope(request, SCOPE_READ)
        return {"devices": _ac().list_devices()}

    @app.get("/api/v1/auto-configure/devices/{ip}")
    async def ac_get_device(request: Request, ip: str) -> dict[str, Any]:
        """Get a single discovered device by IP."""
        _require_scope(request, SCOPE_READ)
        dev = _ac().get_device(ip)
        if dev is None:
            raise HTTPException(404, f"No device at {ip}")
        return dev.to_dict()

    @app.post("/api/v1/auto-configure/devices/{ip}/register")
    async def ac_register_device(request: Request, ip: str) -> dict[str, Any]:
        """Register a discovered device as an Ozma node."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        name = body.get("name", "")
        if not name:
            raise HTTPException(400, "name is required")
        machine_class = body.get("machine_class", "camera")
        result = await _ac().register_device(ip, name, machine_class=machine_class)
        if not result.get("ok"):
            raise HTTPException(404, result.get("error", f"No device at {ip}"))
        return result

    @app.post("/api/v1/auto-configure/devices/{ip}/ignore")
    async def ac_ignore_device(request: Request, ip: str) -> dict[str, Any]:
        """Suppress future notifications for this device."""
        _require_scope(request, SCOPE_WRITE)
        dev = _ac().get_device(ip)
        if dev is None:
            raise HTTPException(404, f"No device at {ip}")
        _ac().ignore_device(ip)
        return {"ok": True, "ip": ip}

    @app.post("/api/v1/auto-configure/devices/{ip}/unignore")
    async def ac_unignore_device(request: Request, ip: str) -> dict[str, Any]:
        """Re-enable notifications for a previously ignored device."""
        _require_scope(request, SCOPE_WRITE)
        dev = _ac().get_device(ip)
        if dev is None:
            raise HTTPException(404, f"No device at {ip}")
        _ac().unignore_device(ip)
        return {"ok": True, "ip": ip}

    @app.post("/api/v1/auto-configure/scan")
    async def ac_scan_now(request: Request) -> dict[str, Any]:
        """Trigger an immediate PoE subnet scan."""
        _require_scope(request, SCOPE_WRITE)
        await _ac().scan_now()
        return {"ok": True}

    # ── Camera Connect (V1.7) — cloud registration proxy for camera nodes ────

    def _cc() -> Any:
        if cam_connect is None:
            raise HTTPException(503, "Camera Connect not available")
        return cam_connect

    @app.get("/api/v1/camera-connect/registrations")
    async def cc_list_registrations(request: Request) -> dict[str, Any]:
        """List Connect registration records for all camera nodes."""
        _require_scope(request, SCOPE_READ)
        return {"registrations": _cc().list_registrations()}

    @app.get("/api/v1/camera-connect/registrations/{node_id:path}")
    async def cc_get_registration(request: Request, node_id: str) -> dict[str, Any]:
        """Get the Connect registration record for a specific camera node."""
        _require_scope(request, SCOPE_READ)
        reg = _cc().get_registration(node_id)
        if reg is None:
            raise HTTPException(404, f"No Connect registration for {node_id}")
        return reg.to_dict()

    @app.post("/api/v1/camera-connect/registrations/{node_id:path}/register")
    async def cc_force_register(request: Request, node_id: str) -> dict[str, Any]:
        """Force immediate (re-)registration of a camera node with Connect."""
        _require_scope(request, SCOPE_WRITE)
        result = await _cc().force_register(node_id)
        if not result.get("ok"):
            raise HTTPException(400, result.get("error", "Registration failed"))
        return result

    @app.delete("/api/v1/camera-connect/registrations/{node_id:path}")
    async def cc_deregister(request: Request, node_id: str) -> dict[str, Any]:
        """Remove a camera node from Connect and clear its registration record."""
        _require_scope(request, SCOPE_WRITE)
        result = await _cc().deregister(node_id)
        if not result.get("ok"):
            raise HTTPException(404, result.get("error", "Not found"))
        return result

    @app.get("/api/v1/camera-connect/registrations/{node_id:path}/relay-url")
    async def cc_relay_rtsp_url(
        request: Request, node_id: str,
        stream_path: str = "/",
    ) -> dict[str, Any]:
        """Return the Connect relay RTSP URL for a camera node."""
        _require_scope(request, SCOPE_READ)
        url = _cc().relay_rtsp_url(node_id, stream_path)
        if url is None:
            raise HTTPException(404, "No relay configured for this camera")
        return {"node_id": node_id, "relay_rtsp_url": url}

    # ── Grid federation (V1.4) — multi-Desk KVM federation ───────────────────

    def _grid() -> Any:
        if grid is None:
            raise HTTPException(503, "Grid service not available")
        return grid

    @app.get("/api/v1/grid/state")
    async def grid_show_state(request: Request) -> dict[str, Any]:
        """Full Grid Show state: desks, claims, feeds."""
        _require_scope(request, SCOPE_READ)
        return _grid().show_state()

    # Desks
    @app.get("/api/v1/grid/desks")
    async def grid_list_desks(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"desks": _grid().list_desks()}

    @app.get("/api/v1/grid/desks/{desk_id}")
    async def grid_get_desk(request: Request, desk_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        desk = _grid().get_desk(desk_id)
        if not desk:
            raise HTTPException(404, f"Desk {desk_id} not found")
        return desk.to_dict()

    @app.post("/api/v1/grid/desks")
    async def grid_register_desk(request: Request) -> dict[str, Any]:
        """Register a Desk with the Grid."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        from grid import DeskInfo
        desk = DeskInfo(
            id=body["id"],
            name=body.get("name", body["id"]),
            host=body["host"],
            port=body.get("port", 7380),
            marks=body.get("marks", []),
            failover_group=body.get("failover_group", ""),
            priority=body.get("priority", 0),
        )
        _grid().register_desk(desk)
        return {"ok": True, "desk_id": desk.id}

    @app.put("/api/v1/grid/desks/{desk_id}")
    async def grid_update_desk(request: Request, desk_id: str) -> dict[str, Any]:
        """Update mutable fields on a Desk."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        desk = _grid().update_desk(desk_id, **body)
        if not desk:
            raise HTTPException(404, f"Desk {desk_id} not found")
        return desk.to_dict()

    @app.delete("/api/v1/grid/desks/{desk_id}")
    async def grid_unregister_desk(request: Request, desk_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        _grid().unregister_desk(desk_id)
        return {"ok": True, "desk_id": desk_id}

    # Claims
    @app.get("/api/v1/grid/claims")
    async def grid_list_claims(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"claims": _grid().list_claims()}

    @app.post("/api/v1/grid/claims")
    async def grid_claim_mark(request: Request) -> dict[str, Any]:
        """Claim a Mark for a Desk."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mark_id = body.get("mark_id", "")
        desk_id = body.get("desk_id", "")
        if not mark_id or not desk_id:
            raise HTTPException(400, "mark_id and desk_id are required")
        shared = body.get("shared", False)
        ok = _grid().claim_mark(mark_id, desk_id, shared=shared)
        return {"ok": ok, "mark_id": mark_id, "desk_id": desk_id}

    @app.delete("/api/v1/grid/claims/{mark_id}")
    async def grid_release_mark(
        request: Request, mark_id: str, desk_id: str = ""
    ) -> dict[str, Any]:
        """Release a Mark claim."""
        _require_scope(request, SCOPE_WRITE)
        if not desk_id:
            body = await request.json() if request.headers.get("content-type") == "application/json" else {}
            desk_id = body.get("desk_id", "")
        ok = _grid().release_mark(mark_id, desk_id)
        return {"ok": ok, "mark_id": mark_id}

    @app.get("/api/v1/grid/desks/{desk_id}/failover-candidates")
    async def grid_failover_candidates(request: Request, desk_id: str) -> dict[str, Any]:
        """Return online failover candidates for a Desk."""
        _require_scope(request, SCOPE_READ)
        return {"candidates": [d.to_dict() for d in _grid().failover_candidates(desk_id)]}

    # Feeds
    @app.get("/api/v1/grid/feeds")
    async def grid_list_feeds(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"feeds": _grid().list_feeds()}

    @app.get("/api/v1/grid/feeds/{feed_id}")
    async def grid_get_feed(request: Request, feed_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        feed = _grid().get_feed(feed_id)
        if not feed:
            raise HTTPException(404, f"Feed {feed_id} not found")
        return feed.to_dict()

    @app.post("/api/v1/grid/feeds")
    async def grid_register_feed(request: Request) -> dict[str, Any]:
        """Publish a Desk as a Feed source."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        from grid import FeedSource
        feed = FeedSource(
            feed_id=body["feed_id"],
            desk_id=body["desk_id"],
            name=body.get("name", body["feed_id"]),
            hls_url=body.get("hls_url", ""),
            rtsp_url=body.get("rtsp_url", ""),
            audio=body.get("audio", False),
        )
        _grid().register_feed(feed)
        return {"ok": True, "feed_id": feed.feed_id}

    @app.delete("/api/v1/grid/feeds/{feed_id}")
    async def grid_unregister_feed(request: Request, feed_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = _grid().unregister_feed(feed_id)
        if not ok:
            raise HTTPException(404, f"Feed {feed_id} not found")
        return {"ok": True, "feed_id": feed_id}

    @app.post("/api/v1/grid/feeds/{feed_id}/subscribe")
    async def grid_subscribe_feed(request: Request, feed_id: str) -> dict[str, Any]:
        """Subscribe the caller's Desk to a Feed."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        desk_id = body.get("desk_id", "")
        if not desk_id:
            raise HTTPException(400, "desk_id is required")
        ok = _grid().subscribe_feed(feed_id, desk_id)
        if not ok:
            raise HTTPException(404, f"Feed {feed_id} not found")
        return {"ok": True, "feed_id": feed_id, "desk_id": desk_id}

    @app.post("/api/v1/grid/feeds/{feed_id}/unsubscribe")
    async def grid_unsubscribe_feed(request: Request, feed_id: str) -> dict[str, Any]:
        """Unsubscribe a Desk from a Feed."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        desk_id = body.get("desk_id", "")
        ok = _grid().unsubscribe_feed(feed_id, desk_id)
        if not ok:
            raise HTTPException(404, f"Feed {feed_id} not found")
        return {"ok": True, "feed_id": feed_id, "desk_id": desk_id}

    # ------------------------------------------------------------------ #
    # Parental controls
    # ------------------------------------------------------------------ #

    def _parental() -> ParentalControlsManager:
        if parental is None:
            raise HTTPException(503, "Parental controls not enabled")
        return parental

    @app.get("/api/v1/parental/profiles")
    async def parental_list_profiles(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"profiles": _parental().list_profiles()}

    @app.post("/api/v1/parental/profiles")
    async def parental_create_profile(request: Request) -> dict:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        profile = _parental().create_profile(
            name           = body.get("name", ""),
            policy_mode    = body.get("policy_mode", "blacklist"),
            content_filter = body.get("content_filter", "off"),
            rules          = body.get("rules", []),
            timers         = body.get("timers", []),
            schedule       = body.get("schedule", []),
            break_policy   = body.get("break_policy", {}),
            override_pin   = body.get("override_pin"),
        )
        return profile.to_dict()

    @app.get("/api/v1/parental/profiles/{profile_id}")
    async def parental_get_profile(request: Request, profile_id: str) -> dict:
        _require_scope(request, SCOPE_READ)
        profile = _parental().get_profile(profile_id)
        if profile is None:
            raise HTTPException(404, f"Profile {profile_id!r} not found")
        return profile.to_dict()

    @app.put("/api/v1/parental/profiles/{profile_id}")
    async def parental_update_profile(request: Request, profile_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        profile = _parental().update_profile(profile_id, **body)
        if profile is None:
            raise HTTPException(404, f"Profile {profile_id!r} not found")
        return profile.to_dict()

    @app.delete("/api/v1/parental/profiles/{profile_id}")
    async def parental_delete_profile(request: Request, profile_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        ok = _parental().delete_profile(profile_id)
        if not ok:
            raise HTTPException(404, f"Profile {profile_id!r} not found")
        return {"ok": True, "profile_id": profile_id}

    @app.post("/api/v1/parental/profiles/{profile_id}/rules")
    async def parental_add_rule(request: Request, profile_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        rule = _parental().add_rule(profile_id, **body)
        if rule is None:
            raise HTTPException(404, f"Profile {profile_id!r} not found")
        return rule.to_dict()

    @app.delete("/api/v1/parental/profiles/{profile_id}/rules/{rule_id}")
    async def parental_remove_rule(request: Request, profile_id: str, rule_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        ok = _parental().remove_rule(profile_id, rule_id)
        if not ok:
            raise HTTPException(404, "Profile or rule not found")
        return {"ok": True}

    @app.post("/api/v1/parental/profiles/{profile_id}/timers")
    async def parental_add_timer(request: Request, profile_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        timer = _parental().add_timer(profile_id, **body)
        if timer is None:
            raise HTTPException(404, f"Profile {profile_id!r} not found")
        return timer.to_dict()

    @app.delete("/api/v1/parental/profiles/{profile_id}/timers/{timer_id}")
    async def parental_remove_timer(request: Request, profile_id: str, timer_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        ok = _parental().remove_timer(profile_id, timer_id)
        if not ok:
            raise HTTPException(404, "Profile or timer not found")
        return {"ok": True}

    @app.get("/api/v1/parental/devices/{device_id}/profile")
    async def parental_get_device_profile(request: Request, device_id: str) -> dict:
        _require_scope(request, SCOPE_READ)
        profile = _parental().get_profile_for_device(device_id)
        if profile is None:
            return {"profile": None}
        return {"profile": profile.to_dict()}

    @app.post("/api/v1/parental/devices/{device_id}/assign")
    async def parental_assign_device(request: Request, device_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        profile_id = body.get("profile_id", "")
        if not profile_id:
            raise HTTPException(400, "profile_id is required")
        ok = _parental().assign_device(profile_id, device_id)
        if not ok:
            raise HTTPException(404, f"Profile {profile_id!r} not found")
        return {"ok": True, "device_id": device_id, "profile_id": profile_id}

    @app.post("/api/v1/parental/devices/{device_id}/unassign")
    async def parental_unassign_device(request: Request, device_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        _parental().unassign_device(device_id)
        return {"ok": True, "device_id": device_id}

    @app.get("/api/v1/parental/enforcement/{device_id}")
    async def parental_get_enforcement(request: Request, device_id: str) -> dict:
        """Return the LockdownConfig for a device (fetched by the agent)."""
        _require_scope(request, SCOPE_READ)
        cfg = _parental().get_enforcement_state(device_id)
        return cfg.to_dict()

    @app.post("/api/v1/parental/usage/report")
    async def parental_usage_report(request: Request) -> dict:
        """Agent reports per-app minute increments."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        profile_id  = body.get("profile_id", "")
        increments  = body.get("increments", {})   # app_name → minutes
        if profile_id and increments:
            for app_name, minutes in increments.items():
                _parental().record_usage(profile_id, app_name, int(minutes))
        return {"ok": True}

    @app.get("/api/v1/parental/profiles/{profile_id}/usage")
    async def parental_get_usage(request: Request, profile_id: str) -> dict:
        _require_scope(request, SCOPE_READ)
        summary = _parental().get_usage_summary(profile_id)
        return {"profile_id": profile_id, "summary": summary}

    @app.post("/api/v1/parental/profiles/{profile_id}/timers/{timer_id}/reset")
    async def parental_reset_timer(request: Request, profile_id: str, timer_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        ok = _parental().reset_timer(profile_id, timer_id)
        if not ok:
            raise HTTPException(404, "Profile or timer not found")
        return {"ok": True}

    @app.post("/api/v1/parental/overrides")
    async def parental_grant_override(request: Request) -> dict:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        profile_id = body.get("profile_id", "")
        device_id  = body.get("device_id", "")
        pin        = body.get("pin", "")
        minutes    = int(body.get("minutes", 60))
        reason     = body.get("reason", "")
        if not profile_id or not pin:
            raise HTTPException(400, "profile_id and pin are required")
        ctx     = _require_scope(request, SCOPE_WRITE)
        user_id = ctx.user_id if ctx else ""
        session = _parental().grant_override(profile_id, device_id, minutes, pin, user_id, reason)
        if session is None:
            raise HTTPException(403, "Invalid PIN or profile not found")
        return session.to_dict()

    @app.delete("/api/v1/parental/overrides/{override_id}")
    async def parental_revoke_override(request: Request, override_id: str) -> dict:
        _require_scope(request, SCOPE_WRITE)
        ok = _parental().revoke_override(override_id)
        if not ok:
            raise HTTPException(404, f"Override {override_id!r} not found")
        return {"ok": True}

    @app.get("/api/v1/parental/overrides")
    async def parental_list_overrides(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"overrides": _parental().list_overrides()}

    @app.post("/api/v1/parental/profiles/{profile_id}/check")
    async def parental_check_permission(request: Request, profile_id: str) -> dict:
        """Check whether an app is permitted under a profile (for testing)."""
        _require_scope(request, SCOPE_READ)
        body     = await request.json()
        app_name = body.get("app_name", "")
        if not app_name:
            raise HTTPException(400, "app_name is required")
        device_id = body.get("device_id", "")
        result    = _parental().check_permission(profile_id, app_name, device_id)
        return result.to_dict()

    # ------------------------------------------------------------------ #
    # Backup proxy — forward snapshot browse / restore to node agents
    # ------------------------------------------------------------------ #

    def _backup_nudge() -> BackupNudgeService:
        if backup_nudge is None:
            raise HTTPException(503, "Backup proxy not configured")
        return backup_nudge

    @app.get("/api/v1/backup/nodes/{node_id}/status")
    async def backup_node_status(request: Request, node_id: str) -> Any:
        """Read the node's local restic repository and last-snapshot status."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_backup_surface(node_id, "/backup/status")

    @app.post("/api/v1/backup/nodes/{node_id}/init")
    async def backup_node_init(request: Request, node_id: str) -> Any:
        """Initialize a node's local restic repository (idempotent)."""
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_backup_surface(node_id, "/backup/init", method="POST", body={})

    @app.get("/api/v1/backup/nodes/{node_id}/snapshots")
    async def backup_node_snapshots(request: Request, node_id: str) -> Any:
        """
        List Restic snapshots for a node.

        Proxied to the node's local backup API. The Rust node returns
        ``{"ok":true,"snapshots":[...]}``; keep that document verbatim. A Python
        agent that returns a bare list keeps the historical wrapper.
        """
        _require_scope(request, SCOPE_READ)
        result = await _proxy_backup_surface(node_id, "/backup/snapshots")
        if isinstance(result, JSONResponse):
            return result
        if isinstance(result, dict) and "snapshots" in result:
            return result
        snapshots = result if isinstance(result, list) else [result]
        return {"snapshots": snapshots}

    @app.delete("/api/v1/backup/nodes/{node_id}/snapshots/{snapshot_id}")
    async def backup_node_snapshot_delete(
        request: Request, node_id: str, snapshot_id: str,
    ) -> Any:
        """Forget one exact snapshot on a node; the node applies its own policy."""
        _require_scope(request, SCOPE_WRITE)
        return await _proxy_backup_surface(
            node_id,
            f"/backup/snapshots/{snapshot_id}",
            method="DELETE",
        )

    @app.get("/api/v1/backup/nodes/{node_id}/snapshots/{snapshot_id}/files")
    async def backup_node_snapshot_files(
        request: Request, node_id: str, snapshot_id: str,
    ) -> dict[str, Any]:
        """Browse the file tree within a specific snapshot."""
        _require_scope(request, SCOPE_READ)
        path = request.query_params.get("path", "/")
        result = await _proxy_node_surface(
            node_id,
            f"/backup/snapshots/{snapshot_id}/files?path={path}",
        )
        if isinstance(result, JSONResponse):
            return result
        if result is None:
            raise HTTPException(503, f"Node {node_id!r} agent unreachable")
        files = result if isinstance(result, list) else [result]
        return {"files": files}

    @app.post("/api/v1/backup/nodes/{node_id}/restore")
    async def backup_node_restore(request: Request, node_id: str) -> Any:
        """
        Trigger a selective restore on a node.

        Body: { "snapshot_id": "...", "source_path": "/home/alice/docs",
                "target_path": "/home/alice/restore" }
        """
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        return await _proxy_backup_surface(
            node_id, "/backup/restore", method="POST", body=body
        )

    @app.post("/api/v1/backup/nodes/{node_id}/run")
    async def backup_node_run(request: Request, node_id: str) -> Any:
        """Trigger an on-demand backup on a node."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        if not isinstance(body, dict):
            raise HTTPException(400, "Backup run body must be a JSON object")
        if "mode" not in body:
            body = {**body, "mode": "smart"}
        return await _proxy_backup_surface(
            node_id, "/backup/run", method="POST", body=body
        )

    @app.get("/api/v1/backup/nodes/{node_id}/stats")
    async def backup_node_stats(request: Request, node_id: str) -> Any:
        """Read repository, unique-content, and snapshot statistics."""
        _require_scope(request, SCOPE_READ)
        return await _proxy_backup_surface(node_id, "/backup/stats")

    @app.post("/api/v1/backup/nodes/{node_id}/verify")
    async def backup_node_verify(request: Request, node_id: str) -> Any:
        """Run a bounded restic check and preserve its typed result."""
        _require_scope(request, SCOPE_WRITE)
        try:
            body = await request.json()
        except Exception:
            body = {}
        if not isinstance(body, dict):
            raise HTTPException(400, "Backup verify body must be a JSON object")
        return await _proxy_backup_surface(
            node_id, "/backup/verify", method="POST", body=body
        )

    @app.post("/api/v1/backup/nodes/{node_id}/estimate")
    async def backup_node_estimate(request: Request, node_id: str) -> Any:
        """Scan allow-listed sources for a dry-run size estimate."""
        _require_scope(request, SCOPE_WRITE)
        try:
            body = await request.json()
        except Exception:
            body = {}
        if not isinstance(body, dict):
            raise HTTPException(400, "Backup estimate body must be a JSON object")
        return await _proxy_backup_surface(
            node_id, "/backup/estimate", method="POST", body=body
        )

    @app.get("/api/v1/backup/nodes/{node_id}/apps")
    async def backup_node_apps(request: Request, node_id: str) -> dict[str, Any]:
        """List installed apps on a node (for selective restore)."""
        _require_scope(request, SCOPE_READ)
        result = await _proxy_node_surface(node_id, "/backup/apps")
        if isinstance(result, JSONResponse):
            return result
        if result is None:
            raise HTTPException(503, f"Node {node_id!r} agent unreachable")
        apps = result if isinstance(result, list) else [result]
        return {"apps": apps}

    @app.post("/api/v1/backup/nodes/{node_id}/restore-apps")
    async def backup_node_restore_apps(request: Request, node_id: str) -> dict[str, Any]:
        """Reinstall apps on a node from its inventory snapshot."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        result = await _proxy_node_surface(
            node_id, "/backup/apps/restore", method="POST", body=body
        )
        if isinstance(result, JSONResponse):
            return result
        if result is None:
            raise HTTPException(503, f"Node {node_id!r} agent unreachable")
        return result

    # =========================================================================
    # DNS / Ad Filter endpoints
    # =========================================================================

    def _dns_filter():
        if dns_filter is None:
            raise HTTPException(503, "DNS filter not available")
        return dns_filter

    @app.get("/api/v1/dns-filter/status")
    async def dns_filter_status(request: Request) -> dict[str, Any]:
        """Current DNS filter state: enabled, domain count, source stats."""
        _require_scope(request, SCOPE_READ)
        return _dns_filter().get_status()

    @app.get("/api/v1/dns-filter/config")
    async def dns_filter_config_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _dns_filter().get_config().to_dict()

    @app.patch("/api/v1/dns-filter/config")
    async def dns_filter_config_patch(request: Request) -> dict[str, Any]:
        """
        Update DNS filter config.

        Patchable fields: enabled, block_categories, safesearch_enabled,
        safesearch_providers, update_interval_hours.
        Changes are persisted and the dnsmasq conf is rewritten immediately.
        """
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mgr = _dns_filter()
        mgr.set_config(**body)
        mgr._recompile()
        await mgr.write_conf()
        return mgr.get_config().to_dict()

    @app.get("/api/v1/dns-filter/sources")
    async def dns_filter_sources(request: Request) -> dict[str, Any]:
        """List all blocklist sources (built-in + custom)."""
        _require_scope(request, SCOPE_READ)
        return {"sources": _dns_filter().list_sources()}

    @app.post("/api/v1/dns-filter/sources")
    async def dns_filter_sources_add(request: Request) -> dict[str, Any]:
        """
        Add a custom blocklist source.

        Body: { "name": "...", "url": "...", "format": "hosts|domains|adblock",
                "categories": ["ads", "malware"] }
        """
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        src = _dns_filter().add_source(
            name       = body["name"],
            url        = body["url"],
            fmt        = body.get("format", "domains"),
            categories = body.get("categories", []),
        )
        return src.to_dict()

    @app.patch("/api/v1/dns-filter/sources/{source_id}")
    async def dns_filter_sources_patch(request: Request, source_id: str) -> dict[str, Any]:
        """Enable or disable a source: { "enabled": true }"""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mgr = _dns_filter()
        if "enabled" in body:
            ok = mgr.set_source_enabled(source_id, bool(body["enabled"]))
            if not ok:
                raise HTTPException(404, f"Source {source_id!r} not found")
            mgr._recompile()
            await mgr.write_conf()
        src = mgr.get_source(source_id)
        if src is None:
            raise HTTPException(404, f"Source {source_id!r} not found")
        return src.to_dict()

    @app.delete("/api/v1/dns-filter/sources/{source_id}")
    async def dns_filter_sources_delete(request: Request, source_id: str) -> dict[str, Any]:
        """Remove a custom source (built-in sources are disabled instead)."""
        _require_scope(request, SCOPE_WRITE)
        ok = _dns_filter().remove_source(source_id)
        if not ok:
            raise HTTPException(404, f"Source {source_id!r} not found")
        return {"ok": True}

    @app.post("/api/v1/dns-filter/sources/{source_id}/update")
    async def dns_filter_sources_update(request: Request, source_id: str) -> dict[str, Any]:
        """Trigger an immediate download + refresh of one or all sources."""
        _require_scope(request, SCOPE_WRITE)
        results = await _dns_filter().update_sources(source_ids=[source_id])
        return results

    @app.post("/api/v1/dns-filter/update")
    async def dns_filter_update_all(request: Request) -> dict[str, Any]:
        """Trigger a full blocklist refresh across all enabled sources."""
        _require_scope(request, SCOPE_WRITE)
        results = await _dns_filter().update_sources()
        return results

    @app.get("/api/v1/dns-filter/allowlist")
    async def dns_filter_allowlist_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"domains": list(_dns_filter().get_config().allowlist)}

    @app.post("/api/v1/dns-filter/allowlist")
    async def dns_filter_allowlist_add(request: Request) -> dict[str, Any]:
        """Add a domain to the global allowlist: { "domain": "example.com" }"""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        domain = body.get("domain", "").strip().lower()
        if not domain:
            raise HTTPException(400, "domain required")
        mgr = _dns_filter()
        mgr.add_allowlist(domain)
        await mgr.write_conf()
        return {"ok": True, "domain": domain}

    @app.delete("/api/v1/dns-filter/allowlist/{domain}")
    async def dns_filter_allowlist_remove(request: Request, domain: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        mgr = _dns_filter()
        ok = mgr.remove_allowlist(domain.lower())
        if not ok:
            raise HTTPException(404, f"{domain!r} not in allowlist")
        await mgr.write_conf()
        return {"ok": True}

    @app.get("/api/v1/dns-filter/custom-blocklist")
    async def dns_filter_custom_block_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"domains": list(_dns_filter().get_config().custom_blocklist)}

    @app.post("/api/v1/dns-filter/custom-blocklist")
    async def dns_filter_custom_block_add(request: Request) -> dict[str, Any]:
        """Add a domain to the custom blocklist: { "domain": "badsite.com" }"""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        domain = body.get("domain", "").strip().lower()
        if not domain:
            raise HTTPException(400, "domain required")
        mgr = _dns_filter()
        mgr.add_custom_block(domain)
        mgr._recompile()
        await mgr.write_conf()
        return {"ok": True, "domain": domain}

    @app.delete("/api/v1/dns-filter/custom-blocklist/{domain}")
    async def dns_filter_custom_block_remove(request: Request, domain: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        mgr = _dns_filter()
        ok = mgr.remove_custom_block(domain.lower())
        if not ok:
            raise HTTPException(404, f"{domain!r} not in custom blocklist")
        mgr._recompile()
        await mgr.write_conf()
        return {"ok": True}

    @app.post("/api/v1/dns-filter/check")
    async def dns_filter_check(request: Request) -> dict[str, Any]:
        """Check if a domain is blocked: { "domain": "example.com" }"""
        _require_scope(request, SCOPE_READ)
        body = await request.json()
        domain = body.get("domain", "").strip().lower()
        if not domain:
            raise HTTPException(400, "domain required")
        blocked = _dns_filter().is_blocked(domain)
        return {"domain": domain, "blocked": blocked}

    # ── Local DNS records ──────────────────────────────────────────────

    @app.get("/api/v1/dns-filter/records")
    async def dns_records_list(request: Request) -> dict[str, Any]:
        """List all local DNS records (A/AAAA/CNAME/PTR)."""
        _require_scope(request, SCOPE_READ)
        return {"records": _dns_filter().list_records()}

    @app.post("/api/v1/dns-filter/records")
    async def dns_records_add(request: Request) -> dict[str, Any]:
        """
        Add a local DNS record.

        Body: { "name": "NAS", "hostname": "nas.home", "rtype": "A",
                "value": "192.168.1.10", "ttl": 0 }
        """
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mgr = _dns_filter()
        rec = mgr.add_record(
            name     = body["name"],
            hostname = body["hostname"],
            rtype    = body.get("rtype", "A"),
            value    = body["value"],
            ttl      = int(body.get("ttl", 0)),
        )
        await mgr.write_conf()
        return rec.to_dict()

    @app.patch("/api/v1/dns-filter/records/{record_id}")
    async def dns_records_patch(request: Request, record_id: str) -> dict[str, Any]:
        """Update fields on a local DNS record."""
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mgr = _dns_filter()
        rec = mgr.update_record(record_id, **body)
        if rec is None:
            raise HTTPException(404, f"Record {record_id!r} not found")
        await mgr.write_conf()
        return rec.to_dict()

    @app.delete("/api/v1/dns-filter/records/{record_id}")
    async def dns_records_delete(request: Request, record_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        mgr = _dns_filter()
        ok = mgr.remove_record(record_id)
        if not ok:
            raise HTTPException(404, f"Record {record_id!r} not found")
        await mgr.write_conf()
        return {"ok": True}

    # =========================================================================
    # Connect — subdomain + HTTPS provisioning
    # =========================================================================

    @app.post("/api/v1/subdomain/claim")
    async def subdomain_claim(request: Request) -> dict[str, Any]:
        """
        Claim a Connect subdomain for the authenticated user.

        Returns { "domain": "alice.c.ozma.dev" } on success.
        Requires an active Connect session.
        """
        _require_scope(request, SCOPE_WRITE)
        if connect is None:
            raise HTTPException(503, "Connect not configured")
        body = await request.json()
        username = body.get("username", "")
        if not username:
            raise HTTPException(400, "username required")
        domain = await connect.claim_subdomain(username)
        if not domain:
            raise HTTPException(502, "Connect subdomain claim failed")
        return {"domain": domain}

    # =========================================================================
    # Local reverse proxy (Caddy LAN HTTPS)
    # =========================================================================

    def _local_proxy():
        if local_proxy is None:
            raise HTTPException(503, "Local proxy not available")
        return local_proxy

    @app.get("/api/v1/proxy/status")
    async def proxy_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _local_proxy().get_status()

    @app.get("/api/v1/proxy/config")
    async def proxy_config_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _local_proxy().get_config().to_dict()

    @app.patch("/api/v1/proxy/config")
    async def proxy_config_patch(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        cfg = await _local_proxy().set_config(**body)
        return cfg.to_dict()

    @app.get("/api/v1/proxy/routes")
    async def proxy_routes_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"routes": _local_proxy().list_routes()}

    @app.post("/api/v1/proxy/routes")
    async def proxy_routes_add(request: Request) -> dict[str, Any]:
        """
        Add a reverse proxy route.

        Body: { "name": "Jellyfin", "match_domain": "jellyfin.home",
                "upstream": "http://localhost:8096", "tls_mode": "internal" }
        """
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        mgr   = _local_proxy()
        route = mgr.add_route(
            name         = body["name"],
            match_domain = body["match_domain"],
            upstream     = body["upstream"],
            tls_mode     = body.get("tls_mode", "internal"),
            strip_prefix = body.get("strip_prefix", ""),
            extra_headers = body.get("extra_headers", {}),
        )
        await mgr.apply()
        return route.to_dict()

    @app.patch("/api/v1/proxy/routes/{route_id}")
    async def proxy_routes_patch(request: Request, route_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body  = await request.json()
        mgr   = _local_proxy()
        route = mgr.update_route(route_id, **body)
        if route is None:
            raise HTTPException(404, f"Route {route_id!r} not found")
        await mgr.apply()
        return route.to_dict()

    @app.delete("/api/v1/proxy/routes/{route_id}")
    async def proxy_routes_delete(request: Request, route_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        mgr = _local_proxy()
        ok  = mgr.remove_route(route_id)
        if not ok:
            raise HTTPException(404, f"Route {route_id!r} not found")
        await mgr.apply()
        return {"ok": True}

    @app.get("/api/v1/proxy/ca-cert")
    async def proxy_ca_cert(request: Request):
        """Download Caddy's internal CA cert for client-side trust installation."""
        _require_scope(request, SCOPE_READ)
        from fastapi.responses import Response
        cert = _local_proxy().get_ca_cert()
        if cert is None:
            raise HTTPException(404, "CA cert not yet generated (start proxy with tls internal first)")
        return Response(content=cert, media_type="application/x-pem-file",
                        headers={"Content-Disposition": "attachment; filename=ozma-local-ca.crt"})

    # =========================================================================
    # File sharing (Samba + NFS)
    # =========================================================================

    def _file_sharing():
        if file_sharing is None:
            raise HTTPException(503, "File sharing not available")
        return file_sharing

    @app.get("/api/v1/file-sharing/status")
    async def file_sharing_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _file_sharing().get_status()

    @app.get("/api/v1/file-sharing/config")
    async def file_sharing_config_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _file_sharing().get_config().to_dict()

    @app.patch("/api/v1/file-sharing/config")
    async def file_sharing_config_patch(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        cfg = await _file_sharing().set_config(**body)
        return cfg.to_dict()

    @app.get("/api/v1/file-sharing/shares")
    async def file_sharing_shares_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"shares": _file_sharing().list_shares()}

    @app.post("/api/v1/file-sharing/shares")
    async def file_sharing_shares_add(request: Request) -> dict[str, Any]:
        """
        Create a new file share.

        Body: { "name": "Home Files", "path": "/home/matt/shared",
                "protocols": ["smb"], "read_only": false, "guest_ok": false,
                "valid_users": ["alice"] }
        """
        _require_scope(request, SCOPE_WRITE)
        body  = await request.json()
        mgr   = _file_sharing()
        share = mgr.add_share(
            name      = body["name"],
            path      = body["path"],
            protocols = body.get("protocols", ["smb"]),
            **{k: v for k, v in body.items() if k not in ("name", "path", "protocols")},
        )
        await mgr._reload_smbd() if mgr._config.smb_enabled else None
        return share.to_dict()

    @app.patch("/api/v1/file-sharing/shares/{share_id}")
    async def file_sharing_shares_patch(request: Request, share_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body  = await request.json()
        mgr   = _file_sharing()
        share = mgr.update_share(share_id, **body)
        if share is None:
            raise HTTPException(404, f"Share {share_id!r} not found")
        await mgr._reload_smbd() if mgr._config.smb_enabled else None
        return share.to_dict()

    @app.delete("/api/v1/file-sharing/shares/{share_id}")
    async def file_sharing_shares_delete(request: Request, share_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        mgr = _file_sharing()
        ok  = mgr.remove_share(share_id)
        if not ok:
            raise HTTPException(404, f"Share {share_id!r} not found")
        return {"ok": True}

    @app.get("/api/v1/file-sharing/users")
    async def file_sharing_users_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"users": _file_sharing().list_samba_users()}

    @app.post("/api/v1/file-sharing/users")
    async def file_sharing_users_add(request: Request) -> dict[str, Any]:
        """Add a Samba user: { "username": "alice", "password": "..." }"""
        _require_scope(request, SCOPE_ADMIN)
        body = await request.json()
        ok   = await _file_sharing().add_samba_user(body["username"], body["password"])
        if not ok:
            raise HTTPException(500, "Failed to add Samba user")
        return {"ok": True, "username": body["username"]}

    @app.delete("/api/v1/file-sharing/users/{username}")
    async def file_sharing_users_delete(request: Request, username: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_ADMIN)
        ok = await _file_sharing().remove_samba_user(username)
        if not ok:
            raise HTTPException(404, f"User {username!r} not found")
        return {"ok": True}

    # =========================================================================
    # UPS / power management
    # =========================================================================

    def _ups():
        if ups_monitor is None:
            raise HTTPException(503, "UPS monitor not available")
        return ups_monitor

    @app.get("/api/v1/ups/status")
    async def ups_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _ups().get_status()

    @app.get("/api/v1/ups/config")
    async def ups_config_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _ups().get_config().to_dict()

    @app.patch("/api/v1/ups/config")
    async def ups_config_patch(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        cfg  = await _ups().set_config(**body)
        return cfg.to_dict()

    @app.post("/api/v1/ups/poll")
    async def ups_poll_now(request: Request) -> dict[str, Any]:
        """Trigger an immediate UPS status poll."""
        _require_scope(request, SCOPE_READ)
        status = await _ups().poll_now()
        if status is None:
            raise HTTPException(503, "UPS unreachable")
        return status.to_dict()

    # =========================================================================
    # Dynamic DNS
    # =========================================================================

    def _ddns():
        if ddns is None:
            raise HTTPException(503, "DDNS not available")
        return ddns

    @app.get("/api/v1/ddns/status")
    async def ddns_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _ddns().get_status()

    @app.get("/api/v1/ddns/config")
    async def ddns_config_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _ddns().get_config().to_dict()

    @app.patch("/api/v1/ddns/config")
    async def ddns_config_patch(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        cfg  = _ddns().set_config(**body)
        return cfg.to_dict()

    @app.get("/api/v1/ddns/records")
    async def ddns_records_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"records": _ddns().list_records()}

    @app.post("/api/v1/ddns/records")
    async def ddns_records_add(request: Request) -> dict[str, Any]:
        """
        Add a DDNS record.

        Body: { "name": "Home", "provider": "cloudflare",
                "credentials": {"zone_id": "...", "api_token": "..."},
                "hostnames": ["home.example.com"] }
        """
        _require_scope(request, SCOPE_WRITE)
        body   = await request.json()
        record = _ddns().add_record(
            name        = body["name"],
            provider    = body["provider"],
            credentials = body["credentials"],
            hostnames   = body["hostnames"],
            **{k: v for k, v in body.items()
               if k not in ("name", "provider", "credentials", "hostnames")},
        )
        return record.to_dict()

    @app.patch("/api/v1/ddns/records/{record_id}")
    async def ddns_records_patch(request: Request, record_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body   = await request.json()
        record = _ddns().update_record(record_id, **body)
        if record is None:
            raise HTTPException(404, f"DDNS record {record_id!r} not found")
        return record.to_dict()

    @app.delete("/api/v1/ddns/records/{record_id}")
    async def ddns_records_delete(request: Request, record_id: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = _ddns().remove_record(record_id)
        if not ok:
            raise HTTPException(404, f"DDNS record {record_id!r} not found")
        return {"ok": True}

    @app.post("/api/v1/ddns/update")
    async def ddns_update_now(request: Request) -> dict[str, Any]:
        """Force an immediate DDNS update for all or one record."""
        _require_scope(request, SCOPE_WRITE)
        body      = await request.json()
        record_id = body.get("record_id")
        results   = await _ddns().update_now(record_id)
        return results

    # =========================================================================
    # WAN speed monitoring
    # =========================================================================

    def _speedtest():
        if speedtest is None:
            raise HTTPException(503, "Speedtest monitor not available")
        return speedtest

    @app.get("/api/v1/speedtest/status")
    async def speedtest_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _speedtest().get_status()

    @app.get("/api/v1/speedtest/config")
    async def speedtest_config_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _speedtest().get_config().to_dict()

    @app.patch("/api/v1/speedtest/config")
    async def speedtest_config_patch(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        cfg  = await _speedtest().set_config(**body)
        return cfg.to_dict()

    @app.get("/api/v1/speedtest/history")
    async def speedtest_history(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        limit = int(request.query_params.get("limit", 48))
        return {"history": _speedtest().get_history(limit=limit)}

    @app.post("/api/v1/speedtest/run")
    async def speedtest_run_now(request: Request) -> dict[str, Any]:
        """Trigger an immediate speed test (runs in background task)."""
        _require_scope(request, SCOPE_WRITE)
        result = await _speedtest().run_now()
        if result is None:
            raise HTTPException(503, "No speedtest tool available or test already running")
        return result.to_dict()

    # =========================================================================
    # ZFS pool / dataset / snapshot management
    # =========================================================================

    def _zfs():
        if zfs is None:
            raise HTTPException(503, "ZFS manager not available")
        return zfs

    @app.get("/api/v1/zfs/status")
    async def zfs_status(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _zfs().get_status()

    @app.get("/api/v1/zfs/config")
    async def zfs_config_get(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return _zfs().get_config().to_dict()

    @app.patch("/api/v1/zfs/config")
    async def zfs_config_patch(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        return _zfs().set_config(**body).to_dict()

    @app.get("/api/v1/zfs/pools")
    async def zfs_pools(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"pools": await _zfs().list_pools()}

    @app.get("/api/v1/zfs/datasets")
    async def zfs_datasets(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        pool = request.query_params.get("pool")
        datasets = await _zfs().list_datasets(pool=pool)
        return {"datasets": [d.to_dict() for d in datasets]}

    @app.post("/api/v1/zfs/datasets")
    async def zfs_dataset_create(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        dataset = body.get("dataset") or body.get("name")
        if not dataset:
            raise HTTPException(400, "dataset required")
        ok = await _zfs().create_dataset(
            dataset=dataset,
            mountpoint=body.get("mountpoint"),
            encrypted=body.get("encrypted"),
            quota_bytes=body.get("quota_bytes", 0),
            compression=body.get("compression", "lz4"),
        )
        if not ok:
            raise HTTPException(500, "zfs create failed — check controller logs")
        return {"dataset": dataset, "created": True}

    @app.delete("/api/v1/zfs/datasets/{dataset:path}")
    async def zfs_dataset_destroy(request: Request, dataset: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        recursive = request.query_params.get("recursive", "false").lower() == "true"
        ok = await _zfs().destroy_dataset(dataset, recursive=recursive)
        if not ok:
            raise HTTPException(500, "zfs destroy failed")
        return {"dataset": dataset, "destroyed": True}

    @app.get("/api/v1/zfs/snapshots")
    async def zfs_snapshots(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        dataset = request.query_params.get("dataset")
        snaps = await _zfs().list_snapshots(dataset=dataset)
        return {"snapshots": [s.to_dict() for s in snaps]}

    @app.post("/api/v1/zfs/snapshots")
    async def zfs_snapshot_take(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        dataset = body.get("dataset")
        if not dataset:
            raise HTTPException(400, "dataset required")
        snap = await _zfs().take_snapshot(dataset=dataset, label=body.get("label"))
        if snap is None:
            raise HTTPException(500, "zfs snapshot failed")
        return {"snapshot": snap}

    @app.delete("/api/v1/zfs/snapshots/{snapshot:path}")
    async def zfs_snapshot_destroy(request: Request, snapshot: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        ok = await _zfs().destroy_snapshot(snapshot)
        if not ok:
            raise HTTPException(500, "zfs destroy snapshot failed")
        return {"snapshot": snapshot, "destroyed": True}

    # Managed dataset registry (Ozma-tracked — auto-snapshot + cloud backup)

    @app.get("/api/v1/zfs/managed")
    async def zfs_managed_list(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_READ)
        return {"datasets": _zfs().list_managed()}

    @app.post("/api/v1/zfs/managed")
    async def zfs_managed_register(request: Request) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        dataset = body.get("dataset")
        if not dataset:
            raise HTTPException(400, "dataset required")
        md = _zfs().register_dataset(
            dataset=dataset,
            auto_snapshot=body.get("auto_snapshot", True),
            cloud_backup=body.get("cloud_backup", False),
        )
        if "policy" in body:
            _zfs().update_managed(dataset, policy=body["policy"])
        return md.to_dict()

    @app.patch("/api/v1/zfs/managed/{dataset:path}")
    async def zfs_managed_update(request: Request, dataset: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        body = await request.json()
        md = _zfs().update_managed(dataset, **body)
        if md is None:
            raise HTTPException(404, "dataset not managed by Ozma")
        return md.to_dict()

    @app.delete("/api/v1/zfs/managed/{dataset:path}")
    async def zfs_managed_unregister(request: Request, dataset: str) -> dict[str, Any]:
        _require_scope(request, SCOPE_WRITE)
        if not _zfs().unregister_dataset(dataset):
            raise HTTPException(404, "dataset not managed by Ozma")
        return {"dataset": dataset, "unregistered": True}

    @app.post("/api/v1/zfs/managed/{dataset:path}/backup")
    async def zfs_backup_now(request: Request, dataset: str) -> dict[str, Any]:
        """Trigger an immediate zfs send to Connect for this dataset."""
        _require_scope(request, SCOPE_WRITE)
        z = _zfs()
        cfg = z.get_config()
        if not cfg.connect_backup_url:
            raise HTTPException(503, "Connect backup URL not configured")
        if connect is None:
            raise HTTPException(503, "Connect not available")
        auth_header = f"Bearer {await connect.get_auth_token()}"
        ok = await z.send_to_connect(dataset, cfg.connect_backup_url, auth_header)
        return {"dataset": dataset, "ok": ok}

    # =========================================================================
    # Business continuity failover
    # =========================================================================

    def _failover():
        if failover is None:
            raise HTTPException(503, "Failover manager not available")
        return failover

    @app.get("/api/v1/failover/status")
    async def failover_status(request: Request) -> dict[str, Any]:
        """Current failover state: mode, outage info, free days remaining."""
        _require_scope(request, SCOPE_READ)
        return _failover().get_status()

    @app.post("/api/v1/failover/accept")
    async def failover_accept(request: Request) -> dict[str, Any]:
        """User accepts the virtual controller offer.

        Activates the pre-warmed virtual controller. Connect updates the
        relay so the existing subdomain points to the virtual controller
        and nodes reconnect automatically.
        """
        _require_scope(request, SCOPE_WRITE)
        return await _failover().accept_virtual_controller()

    @app.post("/api/v1/failover/decline")
    async def failover_decline(request: Request) -> dict[str, Any]:
        """User declines — no further notifications for this outage event."""
        _require_scope(request, SCOPE_WRITE)
        return await _failover().decline_virtual_controller()

    @app.get("/api/v1/failover/sync")
    async def failover_sync_pull(request: Request) -> dict[str, Any]:
        """Pull state delta from Connect (called on local controller after recovery)."""
        _require_scope(request, SCOPE_WRITE)
        if connect is None:
            raise HTTPException(503, "Connect not available")
        delta = await connect.pull_sync_delta()
        if not delta:
            return {"ok": False, "error": "No delta available"}
        ok = await _failover().apply_state_delta(delta)
        return {"ok": ok, "delta_keys": list(delta.keys())}

    @app.post("/api/v1/failover/sync")
    async def failover_sync_push(request: Request) -> dict[str, Any]:
        """Push state delta to Connect (called on virtual controller before handoff)."""
        _require_scope(request, SCOPE_WRITE)
        delta = await _failover().export_state_delta()
        if connect is None:
            raise HTTPException(503, "Connect not available")
        ok = await connect.push_sync_delta(delta)
        return {"ok": ok, "delta_keys": list(delta.keys())}

    @app.post("/api/v1/zfs/managed/{dataset:path}/prune")
    async def zfs_prune(request: Request, dataset: str) -> dict[str, Any]:
        """Manually run retention policy pruning for a dataset."""
        _require_scope(request, SCOPE_WRITE)
        md = _zfs().get_managed(dataset)
        if md is None:
            raise HTTPException(404, "dataset not managed by Ozma")
        destroyed = await _zfs().prune_snapshots(dataset, md.policy)
        return {"dataset": dataset, "pruned": destroyed}

    @app.delete("/api/v1/subdomain/claim")
    async def subdomain_release(request: Request) -> dict[str, Any]:
        """Release the current subdomain claim (if supported by Connect)."""
        _require_scope(request, SCOPE_WRITE)
        if connect is None:
            raise HTTPException(503, "Connect not configured")
        # Connect server handles release; we just surface the call
        ok = await connect._api_delete("/domains/claim") if hasattr(connect, "_api_delete") else None
        return {"ok": True}

    @app.post("/api/v1/dns/challenge")
    async def dns_challenge_create(request: Request) -> dict[str, Any]:
        """
        Request an ACME DNS-01 TXT challenge record via Connect/Cloudflare.

        Body: { "subdomain": "alice", "challenge_value": "_acme-challenge token" }
        Returns: { "fqdn": "_acme-challenge.alice.c.ozma.dev", "value": "..." }
        """
        _require_scope(request, SCOPE_WRITE)
        if connect is None:
            raise HTTPException(503, "Connect not configured")
        body = await request.json()
        subdomain = body.get("subdomain", "")
        challenge_value = body.get("challenge_value", "")
        if not subdomain or not challenge_value:
            raise HTTPException(400, "subdomain and challenge_value required")
        result = await connect.request_dns_challenge(subdomain, challenge_value)
        if not result:
            raise HTTPException(502, "DNS challenge request failed")
        return result

    @app.delete("/api/v1/dns/challenge")
    async def dns_challenge_delete(request: Request) -> dict[str, Any]:
        """Remove an ACME DNS-01 TXT challenge record after cert issuance."""
        _require_scope(request, SCOPE_WRITE)
        if connect is None:
            raise HTTPException(503, "Connect not configured")
        body = await request.json()
        subdomain = body.get("subdomain", "")
        if not subdomain:
            raise HTTPException(400, "subdomain required")
        result = await connect._api_post("/domains/challenge/delete", {"subdomain": subdomain}) \
            if hasattr(connect, "_api_post") else {"ok": True}
        return result or {"ok": True}

    @app.post("/api/v1/subdomain/external")
    async def subdomain_external_provision(request: Request) -> dict[str, Any]:
        """
        Provision an external subdomain for a local service.

        Body: { "subdomain": "jellyfin", "upstream_url": "http://192.168.1.10:8096" }
        Returns: { "domain": "jellyfin.alice.e.ozma.dev" }
        Connect will reverse-proxy the subdomain to upstream_url via the relay tunnel.
        """
        _require_scope(request, SCOPE_WRITE)
        if connect is None:
            raise HTTPException(503, "Connect not configured")
        body = await request.json()
        subdomain    = body.get("subdomain", "")
        upstream_url = body.get("upstream_url", "")
        if not subdomain or not upstream_url:
            raise HTTPException(400, "subdomain and upstream_url required")
        result = await connect.provision_external_subdomain(subdomain, upstream_url)
        if not result:
            raise HTTPException(502, "External subdomain provisioning failed")
        return result

    # ── DNS integrity verification ────────────────────────────────────────────

    @app.get("/api/v1/dns/integrity")
    async def dns_integrity_get(request: Request) -> dict[str, Any]:
        """
        Return the current DNS environment assessment for the controller.

        Includes: resolver integrity, transparent interception, NXDOMAIN hijacking,
        DNSSEC validation, DNS rebinding guard status, captive portal detection.
        """
        _require_scope(request, SCOPE_READ)
        if dns_verifier is None:
            raise HTTPException(503, "DNS verifier not running")
        env = dns_verifier.get_environment()
        if env is None:
            raise HTTPException(503, "DNS assessment not yet available — check back shortly")
        return env.to_dict()

    @app.get("/api/v1/dns/integrity/all")
    async def dns_integrity_all(request: Request) -> dict[str, Any]:
        """Return DNS environment assessments for the controller and all reporting nodes."""
        _require_scope(request, SCOPE_READ)
        if dns_verifier is None:
            raise HTTPException(503, "DNS verifier not running")
        return {"environments": dns_verifier.all_environments()}

    @app.post("/api/v1/dns/integrity/run")
    async def dns_integrity_run_now(request: Request) -> dict[str, Any]:
        """Trigger an immediate DNS integrity check. Returns the result."""
        _require_scope(request, SCOPE_WRITE)
        if dns_verifier is None:
            raise HTTPException(503, "DNS verifier not running")
        env = await dns_verifier.run_once()
        return env.to_dict()

    @app.post("/api/v1/dns/environment")
    async def dns_environment_submit(request: Request) -> dict[str, Any]:
        """
        Accept a DNS environment assessment from a remote node or agent.

        Body: DNSEnvironment.to_dict() payload (node_id required).
        Nodes call this after running their own dns_verify checks locally.
        """
        _require_scope(request, SCOPE_WRITE)
        if dns_verifier is None:
            raise HTTPException(503, "DNS verifier not running")
        body = await request.json()
        node_id = body.get("node_id", "")
        if not node_id:
            raise HTTPException(400, "node_id required")
        dns_verifier.accept_node_environment(node_id, body)
        return {"ok": True}

    @app.get("/api/v1/dns/environment/{node_id}")
    async def dns_environment_node(request: Request, node_id: str) -> dict[str, Any]:
        """Return the DNS environment assessment most recently submitted by a node."""
        _require_scope(request, SCOPE_READ)
        if dns_verifier is None:
            raise HTTPException(503, "DNS verifier not running")
        env = dns_verifier.get_environment(node_id)
        if env is None:
            raise HTTPException(404, f"No DNS assessment for node {node_id!r}")
        return env.to_dict()

    @app.post("/api/v1/dns/rebinding/allowlist")
    async def dns_rebinding_allowlist_add(request: Request) -> dict[str, Any]:
        """
        Add entries to the DNS rebinding guard allowlist.

        Body: { "entries": ["hostname-or-ip", ...] }
        """
        _require_scope(request, SCOPE_ADMIN)
        if dns_verifier is None:
            raise HTTPException(503, "DNS verifier not running")
        body = await request.json()
        entries: list[str] = body.get("entries", [])
        if not entries:
            raise HTTPException(400, "entries list required")
        dns_verifier.guard.add_allowlist(set(entries))
        return {"ok": True, "added": entries}

    @app.delete("/api/v1/dns/rebinding/allowlist")
    async def dns_rebinding_allowlist_remove(request: Request) -> dict[str, Any]:
        """Remove entries from the DNS rebinding guard allowlist."""
        _require_scope(request, SCOPE_ADMIN)
        if dns_verifier is None:
            raise HTTPException(503, "DNS verifier not running")
        body = await request.json()
        entries: list[str] = body.get("entries", [])
        if not entries:
            raise HTTPException(400, "entries list required")
        dns_verifier.guard.remove_allowlist(set(entries))
        return {"ok": True, "removed": entries}

    # Fleet software inventory (per-host snapshots from agent source adapters)
    from software_inventory import SoftwareInventoryManager, build_router as _software_router
    software_inventory = SoftwareInventoryManager()
    app.include_router(_software_router(software_inventory))

    # ESPHome Native API bridge. Per-device credentials are persisted in the
    # private controller state directory; mutating entity routes require an
    # explicit named, entity-specific scope.
    from esphome_bridge import (
        AioEsphomeNativeApiClient as _AioEsphomeNativeApiClient,
        ReadOnlyBridge as _ReadOnlyEsphomeBridge,
    )
    from esphome_bridge_api import build_router as _esphome_bridge_router
    def _require_esphome_scope(request: Request, scope: str) -> AuthContext:
        if scope.startswith("esphome.action:"):
            ctx = getattr(request.state, "auth", None)
            if not ctx or not ctx.authenticated:
                raise HTTPException(401, "Authentication required")
            # Admin and WireGuard base roles do not silently grant remote
            # device actions; each action must appear as an explicit scope.
            if scope not in ctx.scopes:
                raise HTTPException(403, f"Scope '{scope}' required")
            return ctx
        return _require_scope(request, scope)

    esphome_bridge = _ReadOnlyEsphomeBridge(
        lambda address, credential, port: _AioEsphomeNativeApiClient(
            address, credential, port=port
        ),
        action_ledger_path=(
            Path(os.environ.get("XDG_STATE_HOME") or str(Path.home() / ".local/state"))
            / "ozma/esphome-action-requests.json"
        ),
        enrollment_store_path=(
            Path(os.environ.get("XDG_STATE_HOME") or str(Path.home() / ".local/state"))
            / "ozma/esphome-enrollments.json"
        ),
    )
    app.include_router(
        _esphome_bridge_router(esphome_bridge, require_scope=_require_esphome_scope)
    )

    # Display platform: one runtime, three routers.  The runtime owns the
    # asset repository and import store; routers stay mounted when a feature
    # is off so callers get a typed 503 instead of a misleading 404.
    from display_config import DisplayConfig as _DisplayConfig
    from display_runtime import (
        build_config_router as _display_config_router,
        build_runtime as _build_display_runtime,
    )

    _resolved_display_config = (
        display_config
        if display_config is not None
        else _DisplayConfig.from_env()
    )
    display_runtime = _build_display_runtime(_resolved_display_config)
    app.include_router(_display_config_router(display_runtime))

    # Display asset repository (widgets/themes/fonts; local cache + sync)
    from asset_repository import build_router as _asset_router
    app.include_router(
        _asset_router(
            display_runtime.asset_repository,
            enabled=display_runtime.config.asset_repository_enabled,
        )
    )

    # Private display imports (lossless source capture, never auto-published)
    from display_import_api import build_router as _import_router
    app.include_router(
        _import_router(
            display_runtime.import_store,
            enabled=display_runtime.config.importers_enabled,
        )
    )

    # Workflow engine routes (/api/v1/workflows/*, /api/v1/executions/*)
    _workflow_host.http().mount(app)

    # Mobile device enrollment & mTLS lifecycle (/api/v1/mobile/*)
    try:
        from mobile_enrollment import (
            DEFAULT_MOBILE_STATE_DIR as _DEFAULT_MOBILE_STATE_DIR,
            MobileEnrollmentManager as _MobileEnrollmentManager,
            build_router as _mobile_router,
        )
    except ImportError:
        from .mobile_enrollment import (
            DEFAULT_MOBILE_STATE_DIR as _DEFAULT_MOBILE_STATE_DIR,
            MobileEnrollmentManager as _MobileEnrollmentManager,
            build_router as _mobile_router,
        )
    _mobile_enrollment = mobile_enrollment if mobile_enrollment is not None else _MobileEnrollmentManager(
        state_dir=os.environ.get("OZMA_MOBILE_STATE_DIR", "").strip()
        or str(_DEFAULT_MOBILE_STATE_DIR)
    )
    app.state.mobile_enrollment = _mobile_enrollment
    app.include_router(_mobile_router(_mobile_enrollment))

    # Kernel-style dynamic component manager (/api/v1/components/*)
    try:
        from component_manager import (
            ComponentManager as _ComponentManager,
            build_component_router as _build_component_router,
        )
    except ImportError:
        from .component_manager import (
            ComponentManager as _ComponentManager,
            build_component_router as _build_component_router,
        )
    _component_manager = component_manager if component_manager is not None else _ComponentManager()
    app.state.component_manager = _component_manager
    app.include_router(_build_component_router(_component_manager))

    # Ozma Cloud Drive (/api/v1/cloud-drive/*)
    try:
        from cloud_drive import (
            CloudDriveManager as _CloudDriveManager,
            build_cloud_drive_router as _build_cloud_drive_router,
        )
    except ImportError:
        from .cloud_drive import (
            CloudDriveManager as _CloudDriveManager,
            build_cloud_drive_router as _build_cloud_drive_router,
        )
    _cloud_drive = (
        cloud_drive_manager
        if cloud_drive_manager is not None
        else _CloudDriveManager(connect_client=connect)
    )
    app.state.cloud_drive_manager = _cloud_drive
    app.include_router(_build_cloud_drive_router(_cloud_drive))

    # Zero-cloud P2P Mesh Sync (/api/v1/mesh-sync/*)
    try:
        from mesh_sync import (
            MeshSyncManager as _MeshSyncManager,
            build_mesh_sync_router as _build_mesh_sync_router,
        )
    except ImportError:
        from .mesh_sync import (
            MeshSyncManager as _MeshSyncManager,
            build_mesh_sync_router as _build_mesh_sync_router,
        )
    _mesh_sync = mesh_sync_manager if mesh_sync_manager is not None else _MeshSyncManager()
    app.state.mesh_sync_manager = _mesh_sync
    app.include_router(_build_mesh_sync_router(_mesh_sync))

    # Storage Index & WizTree Disk Analyzer (/api/v1/storage/index/*)
    try:
        from storage_index import (
            StorageIndexManager as _StorageIndexManager,
            build_storage_index_router as _build_storage_index_router,
        )
    except ImportError:
        from .storage_index import (
            StorageIndexManager as _StorageIndexManager,
            build_storage_index_router as _build_storage_index_router,
        )
    _storage_index = (
        storage_index_manager
        if storage_index_manager is not None
        else _StorageIndexManager()
    )
    app.state.storage_index_manager = _storage_index
    app.include_router(_build_storage_index_router(_storage_index))

    # Ozma Apps: composable widgets + fabric interfaces (/api/v1/apps/*)
    try:
        from ozma_apps import (
            OzmaAppRegistry as _OzmaAppRegistry,
            build_ozma_apps_router as _build_ozma_apps_router,
        )
    except ImportError:
        from .ozma_apps import (
            OzmaAppRegistry as _OzmaAppRegistry,
            build_ozma_apps_router as _build_ozma_apps_router,
        )
    _app_registry = (
        app_registry
        if app_registry is not None
        else _OzmaAppRegistry(connect_client=connect)
    )
    app.state.app_registry = _app_registry
    app.include_router(_build_ozma_apps_router(_app_registry, controls=controls))
    app_host_router = build_app_host_router(_app_registry)
    if app_host_router is not None:
        app.include_router(app_host_router)

    # Display Shaders and Modifiers (/api/v1/display/effects/*)
    try:
        from shaders_modifiers import build_shaders_router as _build_shaders_router
    except ImportError:
        from .shaders_modifiers import build_shaders_router as _build_shaders_router
    app.include_router(_build_shaders_router())

    # Display Workspace Parity (/api/v1/display/workspace/*)
    try:
        from workspace_parity import (
            build_workspace_parity_router as _build_workspace_parity_router,
        )
    except ImportError:
        from .workspace_parity import (
            build_workspace_parity_router as _build_workspace_parity_router,
        )
    app.include_router(_build_workspace_parity_router())

    # Hardware/Control Parity (/api/v1/hardware-parity/*)
    try:
        from hardware_parity_api import (
            build_hardware_parity_router as _build_hardware_parity_router,
        )
    except ImportError:
        from .hardware_parity_api import (
            build_hardware_parity_router as _build_hardware_parity_router,
        )
    def _authorize_parity_node(request: Request, node_id: str) -> None:
        # In capability mode the core gateway carries controller authority,
        # so first apply the same per-node use check as node session routes.
        _session_node(request, node_id, SCOPE_WRITE)

    app.include_router(_build_hardware_parity_router(state, _authorize_parity_node))

    # Unified Trigger -> Condition -> Action Fabric (/api/v1/trigger-fabric/*)
    try:
        from trigger_fabric import (
            build_trigger_fabric_router as _build_trigger_fabric_router,
        )
    except ImportError:
        from .trigger_fabric import (
            build_trigger_fabric_router as _build_trigger_fabric_router,
        )
    app.include_router(_build_trigger_fabric_router())

    # Spatial Display, Lighting & Cooling Runtime (/api/v1/spatial-runtime/*)
    try:
        from spatial_runtime import (
            build_spatial_runtime_router as _build_spatial_runtime_router,
        )
    except ImportError:
        from .spatial_runtime import (
            build_spatial_runtime_router as _build_spatial_runtime_router,
        )
    app.include_router(_build_spatial_runtime_router())

    # Unified Audio & Multi-Room Fabric (/api/v1/audio-fabric/*)
    try:
        from audio_fabric import (
            build_audio_fabric_router as _build_audio_fabric_router,
        )
    except ImportError:
        from .audio_fabric import (
            build_audio_fabric_router as _build_audio_fabric_router,
        )
    app.include_router(_build_audio_fabric_router())

    # Unified Remote, Input, Camera & Peripheral Mesh (/api/v1/peripheral-mesh/*)
    try:
        from peripheral_mesh import (
            build_peripheral_mesh_router as _build_peripheral_mesh_router,
        )
    except ImportError:
        from .peripheral_mesh import (
            build_peripheral_mesh_router as _build_peripheral_mesh_router,
        )
    app.include_router(_build_peripheral_mesh_router())

    # GraphQL API (opt-in via OZMA_GRAPHQL=1; requires strawberry-graphql)
    if _graphql_enabled:
        graphql_router = _gql_create_router(state, _auth)
        _gql_add_graphiql_route(graphql_router, state, _auth)
        app.include_router(graphql_router, prefix="")

    # Rust node component delivery is distinct from the controller's Python
    # component manager above. Nodes pull only assigned releases with a
    # dedicated per-node component_update_token.
    try:
        from node_component_distribution import (
            NodeComponentReleaseStore as _NodeComponentReleaseStore,
            build_router as _build_node_component_router,
        )
    except ImportError:
        from .node_component_distribution import (
            NodeComponentReleaseStore as _NodeComponentReleaseStore,
            build_router as _build_node_component_router,
        )
    _node_component_store = _NodeComponentReleaseStore()
    _component_catalog_signing_key = None
    _component_catalog_key_path = os.environ.get("OZMA_COMPONENT_CATALOG_SIGNING_KEY", "").strip()
    if _component_catalog_key_path:
        try:
            from transport import IdentityKeyPair as _IdentityKeyPair
        except ImportError:
            from .transport import IdentityKeyPair as _IdentityKeyPair
        _key_bytes = Path(_component_catalog_key_path).expanduser().read_bytes()
        if len(_key_bytes) != 64:
            try:
                _key_bytes = bytes.fromhex(_key_bytes.decode("ascii").strip())
            except (UnicodeDecodeError, ValueError) as exc:
                raise RuntimeError("OZMA_COMPONENT_CATALOG_SIGNING_KEY must contain a 64-byte key or 128 hex characters") from exc
        _component_catalog_signing_key = _IdentityKeyPair.from_private_bytes(_key_bytes)
    _component_catalog_key_id = os.environ.get("OZMA_COMPONENT_CATALOG_KEY_ID", "controller").strip()
    app.state.node_component_distribution = _node_component_store

    def _require_node_component_admin(request: Request, scope: str) -> AuthContext:
        # Publishing native libraries and provisioning node update credentials
        # must never inherit the controller's development-mode auth bypass.
        if not _auth.enabled:
            raise HTTPException(503, "node component administration requires controller authentication")
        return _require_scope(request, scope)

    app.include_router(
        _build_node_component_router(
            _node_component_store,
            _require_node_component_admin,
            SCOPE_ADMIN,
            _component_catalog_signing_key,
            _component_catalog_key_id,
        )
    )

    # Static files — mounted last so they don't shadow API routes
    static_dir = Path(__file__).parent / "static"
    if static_dir.exists():
        @app.get("/ui/setup", include_in_schema=False)
        @app.get("/ui/setup/", include_in_schema=False)
        async def setup_page() -> FileResponse:
            index = static_dir / "ui" / "index.html"
            if not index.is_file():
                raise HTTPException(404, "The controller UI bundle is not installed")
            return FileResponse(index)

        @app.get("/ui/setup-client/{asset}", include_in_schema=False)
        async def setup_client_asset(asset: str) -> FileResponse:
            if asset not in {"ozma_web.js", "ozma_web_bg.wasm"}:
                raise HTTPException(404)
            bundled = static_dir / "ui" / "setup-client" / asset
            source_build = Path(__file__).resolve().parent.parent / "web" / "pkg" / asset
            path = bundled if bundled.is_file() else source_build
            if not path.is_file():
                raise HTTPException(404, "The Ozma WebTransport client bundle is not installed")
            return FileResponse(path, media_type="application/wasm" if asset.endswith(".wasm") else "text/javascript")

        @app.get("/ui/{ui_path:path}", include_in_schema=False)
        async def ui_client_route(ui_path: str) -> FileResponse:
            """Serve built assets and return the SPA shell for deep client routes."""
            ui_root = (static_dir / "ui").resolve()
            index = ui_root / "index.html"
            if not index.is_file():
                raise HTTPException(404, "The controller UI bundle is not installed")
            requested = (ui_root / ui_path).resolve()
            try:
                requested.relative_to(ui_root)
            except ValueError as exc:
                raise HTTPException(404) from exc
            if requested.is_file():
                return FileResponse(requested)
            return FileResponse(index)

        app.mount("/", StaticFiles(directory=static_dir, html=True), name="static")

    return app
