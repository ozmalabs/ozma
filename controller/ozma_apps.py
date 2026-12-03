# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Ozma Apps: composable widget + fabric interface definitions.

In Ozma, an "app" is not a siloed binary—it is a declarative composition of:
  1. Display IR widgets (rendered identically on web, desktop, Android, display
     sticks, or raw framebuffers),
  2. Fabric connections (read/action bindings into Ozma's storage, audio, mesh,
     telemetry, and node capabilities),
  3. An app category (e.g. ``interactive`` tool, ``dashboard`` with zero
     interaction, ``console``, ``automation``, ``custom``), and
  4. Delivery metadata supporting any target surface, with Ozma Connect
     publishing and installation.
"""

from __future__ import annotations

import copy
import json
import math
import re
import time
import unicodedata
from dataclasses import asdict, dataclass, field
from functools import wraps
from pathlib import Path
from threading import RLock
from typing import Annotated, Any, Callable, Literal
from uuid import uuid4

from fastapi import APIRouter, Body, Depends, HTTPException, Query
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    StrictBool,
    StrictInt,
    field_validator,
    model_validator,
)

if __package__:
    from .app_identity import AppInstanceRef, LogicalId, PresentationBinding, ResourceRef
else:
    from app_identity import AppInstanceRef, LogicalId, PresentationBinding, ResourceRef

try:
    from system_widgets import (
        SYSTEM_WIDGET_TARGETS,
        compile_system_widget,
        detect_desktop_widget_hosts,
        export_system_widget_bundle,
    )
except ImportError:
    from .system_widgets import (
        SYSTEM_WIDGET_TARGETS,
        compile_system_widget,
        detect_desktop_widget_hosts,
        export_system_widget_bundle,
    )

try:
    from native_ui_sets import (
        NATIVE_UI_SETS,
        STANDARD_SET_HINTS,
        compile_app_for_native_set,
        compile_remote_display_ir_frame,
        negotiate_display_capabilities,
    )
except ImportError:
    from .native_ui_sets import (
        NATIVE_UI_SETS,
        STANDARD_SET_HINTS,
        compile_app_for_native_set,
        compile_remote_display_ir_frame,
        negotiate_display_capabilities,
    )

APP_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
VALID_CATEGORIES = frozenset({"interactive", "dashboard", "console", "automation", "custom"})
VALID_ORIGINS = frozenset({"reference", "user", "connect"})
VALID_DELIVERY_METHODS = frozenset(
    {
        "web",
        "android",
        "desktop",
        "display-stick",
        "framebuffer",
        "embed",
        "rest",
        "windows-widget",
        "macos-widget",
        "kde-plasmoid",
        "gnome-widget",
        *NATIVE_UI_SETS,
    }
)


class OzmaAppError(ValueError):
    """Typed Ozma App registry error."""

    def __init__(self, message: str, *, status_code: int = 400, code: str = "ozma_app.invalid"):
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.code = code


class WidgetControlAction(BaseModel):
    """Explicit opt-in to a bounded set of media and audio control actions."""

    model_config = ConfigDict(extra="forbid")

    action: Literal[
        "media.play",
        "media.pause",
        "media.toggle_play_pause",
        "media.next",
        "media.previous",
        "media.seek",
        "audio.endpoint.volume",
        "audio.endpoint.mute",
        "audio.endpoint.toggle_mute",
        "audio.stream.volume",
        "audio.stream.mute",
        "audio.stream.toggle_mute",
        "audio.route.gain",
        "audio.route.output",
        "audio.route.channel_map",
        "audio.route.mute",
        "audio.route.toggle_mute",
        "audio.route.enable",
        "audio.route.disable",
        "audio.mix_bus.master_gain",
        "audio.mix_bus.mute",
    ]
    target: str = Field(min_length=1, max_length=128)
    session: str | None = Field(default=None, min_length=1, max_length=1024)
    selector: str | None = Field(default=None, min_length=1, max_length=8192)
    destination_id: str | None = Field(default=None, min_length=1, max_length=128)
    channel_map: list[StrictInt] | None = Field(default=None, min_length=1, max_length=8)
    muted: StrictBool | None = None

    @field_validator("target", "session", "selector", "destination_id")
    @classmethod
    def reject_control_characters(cls, value: str | None) -> str | None:
        if value is not None and (
            not value.strip()
            or any(unicodedata.category(char) == "Cc" for char in value)
        ):
            raise ValueError("must be non-empty and must not contain control characters")
        return value

    @field_validator("channel_map")
    @classmethod
    def validate_channel_map(cls, value: list[int] | None) -> list[int] | None:
        if value is not None and any(index < 0 or index > 7 for index in value):
            raise ValueError("channel_map indices must be between 0 and 7")
        return value

    @model_validator(mode="after")
    def validate_action_fields(self) -> "WidgetControlAction":
        if self.action.startswith("media."):
            if (
                self.selector is not None
                or self.muted is not None
                or self.destination_id is not None
                or self.channel_map is not None
            ):
                raise ValueError(
                    "media actions use session, not selector, destination_id, channel_map or muted"
                )
        else:
            if self.session is not None:
                raise ValueError("audio actions use selector, not session")
            if self.selector is None:
                raise ValueError("audio actions require an explicit selector")
            if self.muted is not None and not self.action.endswith(".mute"):
                raise ValueError("muted is only valid for an explicit mute action")
            if self.action == "audio.route.output":
                if self.destination_id is None:
                    raise ValueError("audio.route.output requires a stable destination Plumb ID")
            elif self.destination_id is not None:
                raise ValueError("destination_id is only valid for audio.route.output")
            if self.action == "audio.route.channel_map":
                if self.channel_map is None:
                    raise ValueError("audio.route.channel_map requires a static channel_map")
            elif self.channel_map is not None:
                raise ValueError("channel_map is only valid for audio.route.channel_map")
            if self.action.startswith(("audio.route.", "audio.mix_bus.")):
                try:
                    selector_bytes = len(self.selector.encode("utf-8"))
                except UnicodeEncodeError as error:
                    raise ValueError("route selector must be valid UTF-8") from error
                if selector_bytes > 128:
                    raise ValueError("saved route or mix-bus selector must be at most 128 UTF-8 bytes")
        return self


@dataclass
class FabricBinding:
    binding_id: str
    capability: str
    source_endpoint: str
    action_endpoint: str = ""
    refresh_ms: int = 5000
    stream_topic: str = ""

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class OzmaAppDefinition:
    app_id: str
    name: str
    version: str
    category: str
    origin: str  # "reference" | "user" | "connect"
    description: str
    author: str = "Ozma"
    interactive: bool = True
    delivery_methods: list[str] = field(
        default_factory=lambda: [
            "web",
            "android",
            "desktop",
            "display-stick",
            "windows-widget",
            "macos-widget",
            "kde-plasmoid",
            "gnome-widget",
            *sorted(NATIVE_UI_SETS),
        ]
    )
    fabric_bindings: list[FabricBinding] = field(default_factory=list)
    widgets_ir: dict[str, Any] = field(default_factory=dict)
    set_hints: dict[str, dict[str, Any]] = field(default_factory=dict)
    connect_app_id: str | None = None
    created_at: float = field(default_factory=time.time)
    updated_at: float = field(default_factory=time.time)

    def to_dict(self) -> dict[str, Any]:
        data = asdict(self)
        data["fabric_bindings"] = [b.to_dict() for b in self.fabric_bindings]
        return data


_WIDGET_NODE_ROLES = {
    "button": "button",
    "card": "card",
    "text": "text",
    "metric": "text",
    "badge": "text",
    "select": "input",
    "input": "input",
    "slider": "input",
    "row": "row",
    "column": "column",
    "container": "container",
    "table": "table",
    "link": "link",
    "image": "image",
    "media": "media",
    "window": "window",
    "dialog": "dialog",
    "toolbar": "toolbar",
    "menu": "menu",
    # Chart-like widgets are visual surfaces in a physical scene.
    "treemap": "image",
    "radial_treemap": "image",
    "sunburst": "image",
    "icicle": "image",
    "sankey": "image",
    "flamegraph": "image",
    "chart": "image",
    "gauge": "image",
    "sparkline": "image",
    "list-item": "row",
}

_NODE_SOURCES = {
    "accessibility",
    "dom_snapshot",
    "browser_scene",
    "ocr",
    "vision",
    "composite",
}


def _widget_bounds(widget: dict[str, Any], index: int) -> dict[str, int]:
    raw = widget.get("bounds")
    if isinstance(raw, dict):
        try:
            return {
                "x": int(raw["x"]),
                "y": int(raw["y"]),
                "width": max(0, int(raw["width"])),
                "height": max(0, int(raw["height"])),
            }
        except (KeyError, TypeError, ValueError):
            pass
    try:
        return {
            "x": int(widget["x"]),
            "y": int(widget["y"]),
            "width": max(0, int(widget["width"])),
            "height": max(0, int(widget["height"])),
        }
    except (KeyError, TypeError, ValueError):
        pass
    return {"x": 16, "y": 64 + index * 56, "width": 1048, "height": 48}


def _physical_node(widget: dict[str, Any], index: int) -> dict[str, Any]:
    """Project a widget-like node into a schema-valid PhysicalNode.

    Reference app widgets predate the Physical Scene contract, so their flat
    geometry is normalised to ``bounds`` and their widget role is retained as
    ``widget_role`` while ``role`` uses the Rust ``NodeRole`` vocabulary.
    Unknown widget metadata is preserved for native-set compilers.
    """
    widget_role = str(widget.get("role") or "unknown")
    role = _WIDGET_NODE_ROLES.get(widget_role, "unknown")
    action = widget.get("action_id") or widget.get("control_action")
    source = widget.get("source")
    node: dict[str, Any] = {
        "id": str(widget.get("id") or f"node-{index}"),
        "bounds": _widget_bounds(widget, index),
        "z_order": int(widget.get("z_order", 0)),
        "role": role,
        "interactive": bool(widget.get("interactive")) or bool(action) or role in {"button", "input"},
        "focused": bool(widget.get("focused")),
        "occluded": bool(widget.get("occluded")),
        "source": source if source in _NODE_SOURCES else "composite",
        "confidence": min(1.0, max(0.0, float(widget.get("confidence", 1.0)))),
        "widget_role": widget_role,
    }
    label = widget.get("label")
    if label is not None:
        node["label"] = str(label)
    value = widget.get("value")
    if value is not None:
        node["value"] = str(value)
    children = widget.get("children")
    if isinstance(children, list):
        normalized = [
            _physical_node(child, child_index)
            for child_index, child in enumerate(children)
            if isinstance(child, dict)
        ]
        if normalized:
            node["children"] = normalized
    for key, value in widget.items():
        if key not in node and key not in {"x", "y", "width", "height", "bounds", "children"}:
            node[key] = value
    return node


def _ir_scene(scene_id: str, title: str, widgets: list[dict[str, Any]]) -> dict[str, Any]:
    root = _physical_node(
        {
            "id": f"{scene_id}-root",
            "bounds": {"x": 0, "y": 0, "width": 1080, "height": 1920},
            "role": "card",
            "label": title,
            "children": widgets,
        },
        0,
    )
    return {
        "schema": "org.ozma.physical-scene/1",
        "scene_id": scene_id,
        "viewport": {"x": 0, "y": 0, "width": 1080, "height": 1920},
        "nodes": [root],
    }


def _reference_apps() -> list[OzmaAppDefinition]:
    return [
        OzmaAppDefinition(
            app_id="disk-analyzer",
            name="Disk Analyzer",
            version="1.0.0",
            category="interactive",
            origin="reference",
            description="WizTree-style disk treemap, top files, duplicates, and virtual block savings composed from Storage Index widgets and fabric bindings.",
            interactive=True,
            delivery_methods=[
                "web",
                "android",
                "desktop",
                "display-stick",
                "windows-widget",
                "macos-widget",
                "kde-plasmoid",
                "gnome-widget",
            ],
            fabric_bindings=[
                FabricBinding(
                    binding_id="treemap",
                    capability="storage.index.treemap",
                    source_endpoint="/api/v1/storage/index/roots/{root_id}/treemap",
                    action_endpoint="/api/v1/storage/index/roots/{root_id}/scan",
                    refresh_ms=10000,
                    stream_topic="storage.index.treemap",
                ),
                FabricBinding(
                    binding_id="top-files",
                    capability="storage.index.top_files",
                    source_endpoint="/api/v1/storage/index/roots/{root_id}/top-files",
                    stream_topic="storage.index.top_files",
                ),
                FabricBinding(
                    binding_id="extensions",
                    capability="storage.index.extensions",
                    source_endpoint="/api/v1/storage/index/roots/{root_id}/extensions",
                ),
                FabricBinding(
                    binding_id="duplicates",
                    capability="storage.index.duplicates",
                    source_endpoint="/api/v1/storage/index/roots/{root_id}/duplicates",
                ),
            ],
            widgets_ir=_ir_scene(
                "disk-analyzer",
                "Disk Analyzer",
                [
                    {
                        "id": "storage-viz-selector",
                        "role": "select",
                        "label": "Visualization",
                        "options": [
                            "treemap",
                            "radial_treemap",
                            "sunburst",
                            "icicle",
                            "sankey",
                            "flamegraph",
                            "bar",
                        ],
                        "default": "treemap",
                        "action_id": "storage-select-viz",
                    },
                    {"id": "storage-treemap-card", "role": "treemap", "label": "Directory Treemap"},
                    {"id": "storage-radial-treemap", "role": "radial_treemap", "label": "Radial Storage Breakdown"},
                    {"id": "storage-sunburst", "role": "sunburst", "label": "Sunburst Breakdown"},
                    {"id": "storage-icicle", "role": "icicle", "label": "Icicle Partition"},
                    {"id": "storage-sankey", "role": "sankey", "label": "Directory Flow Sankey"},
                    {"id": "storage-flamegraph", "role": "flamegraph", "label": "Storage Flamegraph"},
                    {"id": "storage-top-files-card", "role": "card", "label": "Largest Files"},
                    {"id": "storage-extensions-card", "role": "card", "label": "File Types"},
                    {"id": "storage-duplicates-card", "role": "card", "label": "Duplicates"},
                    {"id": "storage-scan-btn", "role": "button", "label": "Rescan", "action_id": "storage-scan"},
                ],
            ),
        ),
        OzmaAppDefinition(
            app_id="lighting-studio",
            name="Lighting Studio",
            version="1.0.0",
            category="interactive",
            origin="reference",
            description="SignalRGB-class 3D/2D spatial RGB canvas tied to Ozma room/location mapping, with WLED/DDP/Art-Net/OpenRGB/HID drivers and SignalRGB theme import.",
            interactive=True,
            delivery_methods=[
                "web",
                "android",
                "desktop",
                "display-stick",
            ],
            fabric_bindings=[
                FabricBinding(
                    binding_id="rgb-graph-layout",
                    capability="rgb.spatial_graph",
                    source_endpoint="/api/v1/hardware-parity/node/rgb/graph/layout/get",
                    action_endpoint="/api/v1/hardware-parity/node/rgb/graph/layout",
                    refresh_ms=1000,
                    stream_topic="rgb.graph.layout",
                ),
                FabricBinding(
                    binding_id="rgb-graph-effect",
                    capability="rgb.effect_shader",
                    source_endpoint="/api/v1/hardware-parity/node/rgb/graph/frame",
                    action_endpoint="/api/v1/hardware-parity/node/rgb/graph/effect",
                    refresh_ms=250,
                    stream_topic="rgb.graph.frames",
                ),
                FabricBinding(
                    binding_id="rgb-signalrgb-import",
                    capability="rgb.signalrgb_import",
                    source_endpoint="/api/v1/hardware-parity/node/rgb/graph/drivers",
                    action_endpoint="/api/v1/hardware-parity/node/rgb/graph/import",
                ),
            ],
            widgets_ir=_ir_scene(
                "lighting-studio",
                "Lighting Studio",
                [
                    {
                        "id": "rgb-canvas-presentation-mode",
                        "role": "selector",
                        "label": "Canvas Presentation",
                        "options": ["2d", "3d"],
                        "value": "2d",
                    },
                    {"id": "rgb-room-canvas", "role": "custom", "label": "3D/2D Room Spatial Canvas"},
                    {"id": "rgb-effect-preset", "role": "selector", "label": "Effect Preset", "options": ["rainbow_wave", "aurora", "audio_spectrum_ring", "ambilight", "solid"], "value": "rainbow_wave"},
                    {"id": "rgb-driver-cards", "role": "card", "label": "Connected RGB Drivers"},
                    {"id": "rgb-import-signalrgb-btn", "role": "button", "label": "Import SignalRGB", "action_id": "rgb-import-signalrgb"},
                ],
            ),
        ),
        OzmaAppDefinition(
            app_id="audio-mixer",
            name="Audio Mixer",
            version="1.0.0",
            category="interactive",
            origin="reference",
            description="VoiceMeeter/VB-Matrix-style multi-machine audio routing, gain, mute, and room EQ composed over Ozma's audio fabric.",
            interactive=True,
            delivery_methods=[
                "web",
                "android",
                "desktop",
                "display-stick",
                "windows-widget",
                "macos-widget",
                "kde-plasmoid",
                "gnome-widget",
            ],
            fabric_bindings=[
                FabricBinding(
                    binding_id="audio-nodes",
                    capability="audio.nodes",
                    source_endpoint="/api/v1/audio/nodes",
                    action_endpoint="/api/v1/audio/routes",
                    refresh_ms=2000,
                    stream_topic="audio.nodes.telemetry",
                ),
                FabricBinding(
                    binding_id="room-eq",
                    capability="audio.room_eq",
                    source_endpoint="/api/v1/audio/eq",
                    action_endpoint="/api/v1/audio/eq",
                    stream_topic="audio.room_eq.updates",
                ),
            ],
            widgets_ir=_ir_scene(
                "audio-mixer",
                "Audio Mixer",
                [
                    {"id": "mixer-master-fader", "role": "metric", "label": "Master Gain", "value": "0.0 dB"},
                    {"id": "mixer-routing-sankey", "role": "sankey", "label": "Audio Routing Flow"},
                    {"id": "mixer-channels", "role": "card", "label": "Mesh Audio Channels"},
                    {"id": "mixer-mute-btn", "role": "button", "label": "Mute Master", "action_id": "audio-mute-master"},
                ],
            ),
        ),
        OzmaAppDefinition(
            app_id="system-dashboard",
            name="System Telemetry Dashboard",
            version="1.0.0",
            category="dashboard",
            origin="reference",
            description="Non-interactive ambient fleet, thermal, and storage status wallboard.",
            interactive=False,
            delivery_methods=[
                "web",
                "android",
                "desktop",
                "display-stick",
                "framebuffer",
                "windows-widget",
                "macos-widget",
                "kde-plasmoid",
                "gnome-widget",
            ],
            fabric_bindings=[
                FabricBinding(
                    binding_id="fleet-nodes",
                    capability="fleet.nodes",
                    source_endpoint="/api/v1/nodes",
                    refresh_ms=5000,
                ),
                FabricBinding(
                    binding_id="metrics",
                    capability="telemetry.prometheus",
                    source_endpoint="/metrics",
                    refresh_ms=5000,
                ),
            ],
            widgets_ir=_ir_scene(
                "system-dashboard",
                "System Telemetry Dashboard",
                [
                    {"id": "dash-fleet-health", "role": "text", "label": "Fleet Status", "value": "Online"},
                    {"id": "dash-thermals", "role": "metric", "label": "Peak Thermal", "value": "54 C"},
                    {"id": "dash-storage-savings", "role": "metric", "label": "Virtual Savings", "value": "0 B"},
                ],
            ),
        ),
        OzmaAppDefinition(
            app_id="video-doorbell",
            name="Two-Way Video Doorbell",
            version="1.0.0",
            category="console",
            origin="reference",
            description="Two-way camera/audio doorbell interface composed of Display IR doorbell widgets and phone uplink/downlink fabric streams.",
            interactive=True,
            delivery_methods=[
                "web",
                "android",
                "desktop",
                "display-stick",
                "windows-widget",
                "macos-widget",
                "kde-plasmoid",
                "gnome-widget",
            ],
            fabric_bindings=[
                FabricBinding(
                    binding_id="doorbell-ir",
                    capability="doorbell.display_ir",
                    source_endpoint="/api/v1/nodes/{node_id}/display-ir",
                    action_endpoint="/api/v1/display/ir/action",
                    refresh_ms=1000,
                    stream_topic="doorbell.display_ir.frames",
                ),
                FabricBinding(
                    binding_id="doorbell-video-in",
                    capability="phone.video_uplink",
                    source_endpoint="/api/v1/nodes/{node_id}/phone-video-uplink/latest",
                    stream_topic="phone.video_uplink.stream",
                ),
                FabricBinding(
                    binding_id="doorbell-audio-out",
                    capability="phone.audio_downlink",
                    source_endpoint="/api/v1/nodes/{node_id}/phone-audio-downlink/latest",
                    action_endpoint="/api/v1/nodes/{node_id}/phone-audio-downlink",
                    stream_topic="phone.audio_downlink.stream",
                ),
            ],
            widgets_ir=_ir_scene(
                "video-doorbell",
                "Two-Way Video Doorbell",
                [
                    {"id": "doorbell-status", "role": "text", "label": "Doorbell", "value": "Idle"},
                    {"id": "doorbell-answer-btn", "role": "button", "label": "Answer", "action_id": "doorbell-answer"},
                    {"id": "doorbell-talk-btn", "role": "button", "label": "Push-to-Talk", "action_id": "doorbell-talk"},
                    {"id": "doorbell-unlock-btn", "role": "button", "label": "Unlock", "action_id": "doorbell-unlock"},
                ],
            ),
        ),
        OzmaAppDefinition(
            app_id="mesh-sync",
            name="Mesh Sync",
            version="1.0.0",
            category="interactive",
            origin="reference",
            description="Zero-cloud FastCDC + VectorClock P2P folder & home directory sync interface.",
            interactive=True,
            delivery_methods=["web", "android", "desktop"],
            fabric_bindings=[
                FabricBinding(
                    binding_id="sync-folders",
                    capability="mesh_sync.folders",
                    source_endpoint="/api/v1/mesh-sync/folders",
                    action_endpoint="/api/v1/mesh-sync/folders/{folder_id}/sync",
                    refresh_ms=5000,
                ),
            ],
            widgets_ir=_ir_scene(
                "mesh-sync",
                "Mesh Sync",
                [
                    {"id": "mesh-sync-folders", "role": "card", "label": "Synced Folders"},
                    {"id": "mesh-sync-now-btn", "role": "button", "label": "Sync Now", "action_id": "mesh-sync-now"},
                ],
            ),
        ),
    ]


@dataclass
class _BoundWindow:
    binding: PresentationBinding
    placement: dict[str, Any] = field(default_factory=dict)
    last_frame_seq: int | None = None
    last_nodes: list[dict[str, Any]] | None = None


@dataclass
class _RuntimeSnapshot:
    nodes: list[dict[str, Any]]
    bindings: dict[str, _BoundWindow] = field(default_factory=dict)
    retired_binding_ids: set[str] = field(default_factory=set)
    publisher_revision: int | None = None


def _window_ids(app: OzmaAppDefinition) -> set[str]:
    windows = (app.widgets_ir or {}).get("windows") or []
    return {
        str(window.get("id") or "main") for window in windows if isinstance(window, dict)
    } or {"main"}


def _with_registry_lock(method):
    @wraps(method)
    def locked(self, *args, **kwargs):
        with self._lock:
            return method(self, *args, **kwargs)

    return locked


class OzmaAppRegistry:
    """Registry for reference, user-authored, and Connect-installed Ozma Apps."""

    def __init__(
        self,
        *,
        state_path: str | Path | None = None,
        connect_client: Any | None = None,
        now_fn: Callable[[], float] = time.time,
    ) -> None:
        self._state_path = Path(state_path) if state_path is not None else None
        self._connect_client = connect_client
        self._now = now_fn
        self._lock = RLock()
        self._apps: dict[str, OzmaAppDefinition] = {
            app.app_id: app for app in _reference_apps()
        }
        self._ir_frame_cache: dict[tuple[str, int], list[dict[str, Any]]] = {}
        self._window_targets: dict[str, dict[str, str]] = {}
        self._window_placements: dict[str, dict[str, dict[str, Any]]] = {}
        self._runtimes: dict[AppInstanceRef, _RuntimeSnapshot] = {}
        self._runtime_frame_seq = 0
        if self._state_path is not None and self._state_path.exists():
            self._load_state()

    @_with_registry_lock
    def _save_state(self) -> None:
        if self._state_path is None:
            return
        self._state_path.parent.mkdir(parents=True, exist_ok=True)
        custom = {
            app_id: app.to_dict()
            for app_id, app in self._apps.items()
            if app.origin != "reference"
        }
        tmp = self._state_path.with_suffix(".tmp")
        tmp.write_text(
            json.dumps(
                {
                    "apps": custom,
                    "window_targets": self._window_targets,
                    "window_placements": self._window_placements,
                },
                indent=2,
            ),
            encoding="utf-8",
        )
        tmp.replace(self._state_path)

    def _load_state(self) -> None:
        assert self._state_path is not None
        raw = json.loads(self._state_path.read_text(encoding="utf-8"))
        for app_id, item in raw.get("apps", {}).items():
            bindings = [FabricBinding(**b) for b in item.get("fabric_bindings", [])]
            item_copy = dict(item)
            item_copy["fabric_bindings"] = bindings
            self._apps[app_id] = OzmaAppDefinition(**item_copy)
        self._window_targets = {
            str(app_id): {
                str(window_id): str(display_id)
                for window_id, display_id in targets.items()
            }
            for app_id, targets in raw.get("window_targets", {}).items()
            if isinstance(targets, dict)
        }
        self._window_placements = {
            str(app_id): {
                str(window_id): dict(placement)
                for window_id, placement in placements.items()
                if isinstance(placement, dict)
            }
            for app_id, placements in raw.get("window_placements", {}).items()
            if isinstance(placements, dict)
        }

    def list_apps(
        self,
        *,
        category: str | None = None,
        origin: str | None = None,
        delivery: str | None = None,
    ) -> list[dict[str, Any]]:
        results: list[dict[str, Any]] = []
        for app in self._apps.values():
            if category and app.category != category:
                continue
            if origin and app.origin != origin:
                continue
            if delivery and delivery not in app.delivery_methods:
                continue
            results.append(app.to_dict())
        return results

    def get_app(self, app_id: str) -> OzmaAppDefinition:
        app = self._apps.get(app_id)
        if app is None:
            raise OzmaAppError(f"app '{app_id}' not found", status_code=404, code="ozma_app.not_found")
        return app

    @staticmethod
    def _validate_app_fields(
        *,
        app_id: str,
        category: str,
        delivery_methods: list[str],
        interactive: bool,
    ) -> None:
        if not APP_ID_RE.fullmatch(app_id or ""):
            raise OzmaAppError("invalid app_id", code="ozma_app.invalid_id")
        if category not in VALID_CATEGORIES:
            raise OzmaAppError(f"invalid category '{category}'", code="ozma_app.invalid_category")
        if not delivery_methods or any(m not in VALID_DELIVERY_METHODS for m in delivery_methods):
            raise OzmaAppError(
                "delivery_methods must contain valid delivery targets",
                code="ozma_app.invalid_delivery",
            )
        if category == "dashboard" and interactive:
            raise OzmaAppError(
                "dashboard category apps must have interactive=False",
                code="ozma_app.invalid_dashboard",
            )

    @_with_registry_lock
    def create_app(
        self,
        *,
        app_id: str,
        name: str,
        version: str = "1.0.0",
        category: str = "interactive",
        origin: str = "user",
        description: str = "",
        author: str = "user",
        interactive: bool | None = None,
        delivery_methods: list[str] | None = None,
        fabric_bindings: list[dict[str, Any]] | None = None,
        widgets_ir: dict[str, Any] | None = None,
        set_hints: dict[str, dict[str, Any]] | None = None,
        connect_app_id: str | None = None,
    ) -> OzmaAppDefinition:
        if app_id in self._apps:
            raise OzmaAppError(
                f"app '{app_id}' already exists",
                status_code=409,
                code="ozma_app.already_exists",
            )
        if origin not in ("user", "connect"):
            raise OzmaAppError("custom apps must have origin 'user' or 'connect'", code="ozma_app.invalid_origin")
        resolved_interactive = (category != "dashboard") if interactive is None else interactive
        resolved_deliveries = list(
            delivery_methods
            or [
                "web",
                "android",
                "desktop",
                "display-stick",
                "windows-widget",
                "macos-widget",
                "kde-plasmoid",
                "gnome-widget",
                *sorted(NATIVE_UI_SETS),
            ]
        )
        self._validate_app_fields(
            app_id=app_id,
            category=category,
            delivery_methods=resolved_deliveries,
            interactive=resolved_interactive,
        )
        bindings = [FabricBinding(**b) for b in (fabric_bindings or [])]
        now = self._now()
        app_def = OzmaAppDefinition(
            app_id=app_id,
            name=(name or app_id).strip(),
            version=(version or "1.0.0").strip(),
            category=category,
            origin=origin,
            description=description,
            author=author,
            interactive=resolved_interactive,
            delivery_methods=resolved_deliveries,
            fabric_bindings=bindings,
            widgets_ir=dict(widgets_ir or _ir_scene(app_id, name or app_id, [])),
            set_hints={k: dict(v) for k, v in (set_hints or {}).items()},
            connect_app_id=connect_app_id,
            created_at=now,
            updated_at=now,
        )
        self._apps[app_id] = app_def
        self._save_state()
        return app_def

    @_with_registry_lock
    def update_app(
        self,
        app_id: str,
        *,
        name: str | None = None,
        version: str | None = None,
        description: str | None = None,
        delivery_methods: list[str] | None = None,
        fabric_bindings: list[dict[str, Any]] | None = None,
        widgets_ir: dict[str, Any] | None = None,
        set_hints: dict[str, dict[str, Any]] | None = None,
    ) -> OzmaAppDefinition:
        existing = self.get_app(app_id)
        if existing.origin == "reference":
            raise OzmaAppError(
                "built-in reference apps cannot be overwritten in-place",
                status_code=403,
                code="ozma_app.reference_immutable",
            )
        next_deliveries = list(delivery_methods) if delivery_methods is not None else existing.delivery_methods
        self._validate_app_fields(
            app_id=app_id,
            category=existing.category,
            delivery_methods=next_deliveries,
            interactive=existing.interactive,
        )
        if name is not None:
            existing.name = name.strip()
        if version is not None:
            existing.version = version.strip()
        if description is not None:
            existing.description = description
        existing.delivery_methods = next_deliveries
        if fabric_bindings is not None:
            existing.fabric_bindings = [FabricBinding(**b) for b in fabric_bindings]
        if widgets_ir is not None:
            existing.widgets_ir = dict(widgets_ir)
            valid_window_ids = _window_ids(existing)
            targets = self._window_targets.get(app_id)
            if targets is not None:
                self._window_targets[app_id] = {
                    window_id: display_id
                    for window_id, display_id in targets.items()
                    if window_id in valid_window_ids
                }
            placements = self._window_placements.get(app_id)
            if placements is not None:
                self._window_placements[app_id] = {
                    window_id: placement
                    for window_id, placement in placements.items()
                    if window_id in valid_window_ids
                }
            for instance, runtime in self._runtimes.items():
                if instance.app_id == app_id:
                    for binding_id, bound in list(runtime.bindings.items()):
                        if bound.binding.window.window_id not in valid_window_ids:
                            del runtime.bindings[binding_id]
                            runtime.retired_binding_ids.add(binding_id)
        if set_hints is not None:
            existing.set_hints = {k: dict(v) for k, v in set_hints.items()}
        existing.updated_at = self._now()
        self._save_state()
        return existing

    @_with_registry_lock
    def delete_app(self, app_id: str) -> dict[str, Any]:
        existing = self.get_app(app_id)
        if existing.origin == "reference":
            raise OzmaAppError(
                "built-in reference apps cannot be deleted",
                status_code=403,
                code="ozma_app.reference_immutable",
            )
        self._apps.pop(app_id, None)
        self._window_targets.pop(app_id, None)
        self._window_placements.pop(app_id, None)
        for instance in list(self._runtimes):
            if instance.app_id == app_id:
                del self._runtimes[instance]
        self._save_state()
        return {"ok": True, "deleted": app_id}

    def render_app(self, app_id: str, *, delivery: str = "web") -> dict[str, Any]:
        if delivery not in VALID_DELIVERY_METHODS:
            raise OzmaAppError(f"unsupported delivery method '{delivery}'", code="ozma_app.invalid_delivery")
        app = self.get_app(app_id)
        if delivery not in app.delivery_methods:
            raise OzmaAppError(
                f"app '{app_id}' does not support delivery '{delivery}'",
                status_code=400,
                code="ozma_app.unsupported_delivery",
            )
        payload: dict[str, Any] = {
            "app_id": app.app_id,
            "name": app.name,
            "version": app.version,
            "category": app.category,
            "interactive": app.interactive,
            "delivery": delivery,
            "fabric_bindings": [b.to_dict() for b in app.fabric_bindings],
            "display_ir": app.widgets_ir,
        }
        if delivery in SYSTEM_WIDGET_TARGETS:
            payload["system_widget"] = compile_system_widget(app.to_dict(), delivery)
        if delivery in NATIVE_UI_SETS:
            payload["native_ui"] = compile_app_for_native_set(app.to_dict(), delivery)
        return payload

    @_with_registry_lock
    def publish_runtime_snapshot(
        self,
        instance: AppInstanceRef,
        nodes: list[dict[str, Any]],
    ) -> None:
        """Trusted host producer entry point; update UI without replacing its bindings."""
        self.get_app(instance.app_id)
        snapshot = copy.deepcopy(nodes)
        runtime = self._runtimes.get(instance)
        if runtime is None:
            self._runtimes[instance] = _RuntimeSnapshot(snapshot)
        else:
            runtime.nodes = snapshot

    @_with_registry_lock
    def retire_runtime(self, instance: AppInstanceRef) -> None:
        """The host has stopped this runtime; receiver disconnects do not retire it."""
        self._runtimes.pop(instance, None)

    @_with_registry_lock
    def publish_host_snapshot(
        self,
        app_id: str,
        host: ResourceRef,
        nodes: list[dict[str, Any]],
        revision: int,
        *,
        instance_id: str | None = None,
    ) -> AppInstanceRef:
        instance = AppInstanceRef(app_id=app_id, host=host, instance_id=instance_id or uuid4().hex)
        if instance_id is not None:
            runtime = self._runtime(app_id, instance)
            if runtime.publisher_revision is None or revision <= runtime.publisher_revision:
                raise OzmaAppError(
                    "snapshot revision must advance for a published runtime",
                    status_code=409, code="ozma_app.stale_snapshot",
                )
        self.publish_runtime_snapshot(instance, nodes)
        self._runtimes[instance].publisher_revision = revision
        return instance

    @_with_registry_lock
    def retire_host_runtime(self, instance: AppInstanceRef) -> None:
        runtime = self._runtimes.get(instance)
        if runtime is not None and runtime.publisher_revision is not None:
            self.retire_runtime(instance)

    def _runtime(self, app_id: str, instance: AppInstanceRef) -> _RuntimeSnapshot:
        runtime = self._runtimes.get(instance) if instance.app_id == app_id else None
        if runtime is None:
            raise OzmaAppError("app runtime not found", status_code=404, code="ozma_app.runtime_not_found")
        return runtime

    @staticmethod
    def _bound_window(runtime: _RuntimeSnapshot, binding_id: str) -> _BoundWindow:
        bound = runtime.bindings.get(binding_id)
        if bound is None:
            raise OzmaAppError("presentation binding not found", status_code=404, code="ozma_app.binding_not_found")
        return bound

    @_with_registry_lock
    def bind_window(self, app_id: str, binding: PresentationBinding) -> PresentationBinding:
        runtime = self._runtime(app_id, binding.window.instance)
        self._validate_window(self.get_app(app_id), binding.window.window_id)
        bound = runtime.bindings.get(binding.binding_id)
        if binding.binding_id in runtime.retired_binding_ids or (
            bound is not None and bound.binding != binding
        ):
            raise OzmaAppError(
                "binding ID already used; use a new ID",
                status_code=409, code="ozma_app.binding_conflict",
            )
        if bound is None:
            runtime.bindings[binding.binding_id] = _BoundWindow(binding)
        return binding

    @_with_registry_lock
    def unbind_window(self, app_id: str, instance: AppInstanceRef, binding_id: str) -> None:
        runtime = self._runtime(app_id, instance)
        if runtime.bindings.pop(binding_id, None) is not None:
            runtime.retired_binding_ids.add(binding_id)

    @_with_registry_lock
    def remote_display_ir(
        self,
        app_id: str,
        *,
        frame_seq: int = 1,
        overlay_mode: str | None = None,
        base_seq: int | None = None,
        instance: AppInstanceRef | None = None,
        binding_id: str | None = None,
    ) -> dict[str, Any]:
        app = self.get_app(app_id)
        app_dict = app.to_dict()
        if instance is not None:
            runtime = self._runtime(app_id, instance)
            if runtime.publisher_revision is not None:
                app_dict["interactive"] = False
                app_dict["fabric_bindings"] = []
            bound = self._bound_window(runtime, binding_id) if binding_id is not None else None
            app_dict["widgets_ir"]["nodes"] = runtime.nodes
            self._runtime_frame_seq += 1
            seq = self._runtime_frame_seq
            base_nodes = None
            placements = None
            if bound is not None:
                placements = {bound.binding.window.window_id: bound.placement}
                if base_seq == bound.last_frame_seq:
                    base_nodes = bound.last_nodes
            frame = compile_remote_display_ir_frame(
                app_dict,
                frame_seq=seq,
                overlay_mode=overlay_mode,
                base_seq=base_seq,
                base_nodes=base_nodes,
                window_placements=placements,
                instance=instance,
                binding=bound.binding if bound is not None else None,
            )
            if bound is not None:
                bound.last_frame_seq = seq
                bound.last_nodes = runtime.nodes
            return frame
        if binding_id is not None:
            raise OzmaAppError("a binding requires an app runtime selector")
        base_nodes: list[dict[str, Any]] | None = None
        if base_seq is not None:
            base_nodes = self._ir_frame_cache.get((app_id, base_seq))
        frame = compile_remote_display_ir_frame(
            app_dict,
            frame_seq=frame_seq,
            overlay_mode=overlay_mode,
            base_seq=base_seq if base_nodes is not None else None,
            base_nodes=base_nodes,
            window_targets=self._window_targets.get(app_id),
            window_placements=self._window_placements.get(app_id),
        )
        current_nodes = copy.deepcopy((app_dict.get("widgets_ir") or {}).get("nodes", []))
        self._ir_frame_cache[(app_id, frame_seq)] = current_nodes
        return frame

    @staticmethod
    def _validate_window(app: OzmaAppDefinition, window_id: str) -> None:
        if window_id not in _window_ids(app):
            raise OzmaAppError(
                f"unknown window '{window_id}' for app '{app.app_id}'",
                status_code=404,
                code="ozma_app.window_not_found",
            )

    @_with_registry_lock
    def move_remote_window(
        self,
        app_id: str,
        *,
        window_id: str,
        display_id: str | None,
        frame_seq: int,
        x: int | None = None,
        y: int | None = None,
        width: int | None = None,
        height: int | None = None,
        display_layout: list[dict[str, Any]] | None = None,
        instance: AppInstanceRef | None = None,
        binding_id: str | None = None,
    ) -> dict[str, Any]:
        """Move/resize a remote top-level window in global desktop coordinates."""
        app = self.get_app(app_id)
        if (
            display_id is not None
            and (
                not display_id.strip()
                or len(display_id) > 128
                or any(ord(char) < 32 for char in display_id)
            )
        ):
            raise OzmaAppError(
                "display_id must be a non-empty logical display identifier",
                code="ozma_app.invalid_display",
            )
        self._validate_window(app, window_id)
        if display_id is None and all(value is None for value in (x, y, width, height)):
            raise OzmaAppError(
                "provide a display_id or window bounds",
                code="ozma_app.invalid_placement",
            )
        bounds: dict[str, int] | None = None
        coordinates = (x, y, width, height)
        if any(value is not None for value in coordinates):
            if any(value is None for value in coordinates):
                raise OzmaAppError(
                    "x, y, width, and height must be supplied together",
                    code="ozma_app.invalid_window_bounds",
                )
            if width <= 0 or height <= 0:
                raise OzmaAppError(
                    "window width and height must be positive",
                    code="ozma_app.invalid_window_bounds",
                )
            bounds = {"x": x, "y": y, "width": width, "height": height}
        if instance is not None and binding_id is not None:
            bound = self._bound_window(self._runtime(app_id, instance), binding_id)
            if bound.binding.window.window_id != window_id or (
                display_id is not None and display_id != bound.binding.display_id
            ):
                raise OzmaAppError(
                    "placement does not match the selected binding",
                    status_code=409, code="ozma_app.binding_conflict",
                )
            placement = bound.placement
            display_id = bound.binding.display_id
        elif instance is None and binding_id is None:
            placement = self._window_placements.setdefault(app_id, {}).setdefault(window_id, {})
            if display_id:
                self._window_targets.setdefault(app_id, {})[window_id] = display_id
                placement["display_id"] = display_id
            elif bounds is not None:
                self._window_targets.get(app_id, {}).pop(window_id, None)
                placement.pop("display_id", None)
        else:
            raise OzmaAppError("runtime placement requires an instance and a binding")
        if bounds is not None:
            placement["bounds"] = bounds
        if display_layout is not None:
            placement["display_layout"] = copy.deepcopy(display_layout)
        if instance is None:
            self._save_state()
            latest_seq = max(
                (seq for cached_app, seq in self._ir_frame_cache if cached_app == app_id),
                default=frame_seq,
            )
            frame_seq = max(frame_seq, latest_seq)
        return {
            "ok": True,
            "app_id": app_id,
            "window_id": window_id,
            "display_id": display_id,
            "bounds": bounds,
            "frame": self.remote_display_ir(
                app_id,
                frame_seq=frame_seq + 1,
                instance=instance,
                binding_id=binding_id,
            ),
        }

    @_with_registry_lock
    def handle_remote_display_action(
        self,
        app_id: str,
        *,
        frame_seq: int = 1,
        node_id: str,
        action_id: str,
        params: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        app = self.get_app(app_id)
        if not app.interactive or app.category == "dashboard":
            raise OzmaAppError(
                f"app '{app_id}' is non-interactive and rejects remote display actions",
                status_code=400,
                code="ozma_app.non_interactive",
            )
        optimistic_state = {
            "node_id": node_id,
            "action_id": action_id,
            "params": dict(params or {}),
            "applied_at": self._now(),
            "status": "applied",
        }
        latest_seq = max(
            (seq for cached_app, seq in self._ir_frame_cache if cached_app == app_id),
            default=frame_seq,
        )
        next_seq = max(frame_seq, latest_seq) + 1
        base_seq = frame_seq if (app_id, frame_seq) in self._ir_frame_cache else None
        next_frame = self.remote_display_ir(
            app_id,
            frame_seq=next_seq,
            base_seq=base_seq,
        )
        return {
            "ok": True,
            "app_id": app_id,
            "action_id": action_id,
            "optimistic_state": optimistic_state,
            "next_frame": next_frame,
        }

    def declared_control_action(
        self, app_id: str, *, node_id: str, action_id: str
    ) -> WidgetControlAction | None:
        """Resolve only a control action explicitly declared on this widget."""
        app = self.get_app(app_id)
        if not app.interactive or app.category == "dashboard":
            raise OzmaAppError(
                f"app '{app_id}' is non-interactive and rejects remote display actions",
                status_code=400,
                code="ozma_app.non_interactive",
            )
        matches: list[dict[str, Any]] = []

        def visit(nodes: Any) -> None:
            if not isinstance(nodes, list):
                return
            for node in nodes:
                if not isinstance(node, dict):
                    continue
                if str(node.get("id") or "") == node_id:
                    matches.append(node)
                visit(node.get("children"))

        visit((app.widgets_ir or {}).get("nodes"))
        if not matches:
            return None
        if len(matches) != 1:
            raise OzmaAppError(
                "widget node ID is ambiguous",
                status_code=400,
                code="ozma_app.ambiguous_control_widget",
            )
        node = matches[0]
        raw_descriptor = node.get("control_action")
        if raw_descriptor is None:
            return None
        expected_action_id = str(node.get("action_id") or node_id)
        if action_id != expected_action_id:
            raise OzmaAppError(
                "action ID does not match the declared widget action",
                status_code=400,
                code="ozma_app.control_action_mismatch",
            )
        try:
            return WidgetControlAction.model_validate(raw_descriptor)
        except Exception as err:
            raise OzmaAppError(
                "widget control_action descriptor is invalid",
                status_code=400,
                code="ozma_app.invalid_control_action",
            ) from err

    def negotiate_app(self, app_id: str, capabilities: dict[str, Any]) -> dict[str, Any]:
        app = self.get_app(app_id)
        try:
            negotiated = negotiate_display_capabilities(app.to_dict(), capabilities)
        except ValueError as err:
            raise OzmaAppError(str(err), status_code=400, code="ozma_app.invalid_capabilities") from err
        adapted_app = negotiated["adapted_app"]
        native_set = negotiated["native_set"]
        return {
            "app_id": app_id,
            "native_set": native_set,
            "effective_interactive": negotiated["effective_interactive"],
            "viewport": negotiated["viewport"],
            "hints": negotiated["hints"],
            "native_ui": compile_app_for_native_set(adapted_app, native_set),
            "remote_display_ir": compile_remote_display_ir_frame(
                adapted_app,
                window_targets=self._window_targets.get(app_id),
                window_placements=self._window_placements.get(app_id),
            ),
        }

    def export_system_widget(self, app_id: str, *, target: str, output_dir: str) -> dict[str, Any]:
        if target not in SYSTEM_WIDGET_TARGETS:
            raise OzmaAppError(f"unsupported system widget target '{target}'", code="ozma_app.invalid_delivery")
        app = self.get_app(app_id)
        files = export_system_widget_bundle(app.to_dict(), target, output_dir)
        return {"ok": True, "app_id": app_id, "target": target, "files": files}

    async def publish_to_connect(self, app_id: str) -> dict[str, Any]:
        app = self.get_app(app_id)
        if self._connect_client is None or not getattr(self._connect_client, "authenticated", False):
            raise OzmaAppError(
                "Ozma Connect account is not authenticated",
                status_code=401,
                code="ozma_app.connect_unauthenticated",
            )
        res = await self._connect_client.publish_app(app.to_dict())
        if not res or not res.get("ok"):
            raise OzmaAppError(
                "failed to publish app to Ozma Connect",
                status_code=502,
                code="ozma_app.connect_publish_failed",
            )
        app.connect_app_id = str(res.get("connect_app_id") or app.app_id)
        app.updated_at = self._now()
        self._save_state()
        return {"ok": True, "app_id": app.app_id, "connect_app_id": app.connect_app_id}

    async def list_connect_catalog(self, category: str = "") -> list[dict[str, Any]]:
        if self._connect_client is None or not getattr(self._connect_client, "authenticated", False):
            raise OzmaAppError(
                "Ozma Connect account is not authenticated",
                status_code=401,
                code="ozma_app.connect_unauthenticated",
            )
        return await self._connect_client.list_connect_apps(category=category)

    async def install_from_connect(self, connect_app_id: str) -> OzmaAppDefinition:
        if self._connect_client is None or not getattr(self._connect_client, "authenticated", False):
            raise OzmaAppError(
                "Ozma Connect account is not authenticated",
                status_code=401,
                code="ozma_app.connect_unauthenticated",
            )
        manifest = await self._connect_client.fetch_connect_app(connect_app_id)
        if not manifest:
            raise OzmaAppError(
                f"Connect app '{connect_app_id}' not found",
                status_code=404,
                code="ozma_app.connect_not_found",
            )
        app_id = str(manifest.get("app_id") or connect_app_id)
        if app_id in self._apps and self._apps[app_id].origin != "reference":
            self._apps.pop(app_id, None)
        return self.create_app(
            app_id=app_id,
            name=str(manifest.get("name") or app_id),
            version=str(manifest.get("version") or "1.0.0"),
            category=str(manifest.get("category") or "interactive"),
            origin="connect",
            description=str(manifest.get("description") or ""),
            author=str(manifest.get("author") or "connect"),
            interactive=manifest.get("interactive"),
            delivery_methods=manifest.get("delivery_methods"),
            fabric_bindings=manifest.get("fabric_bindings"),
            widgets_ir=manifest.get("widgets_ir"),
            connect_app_id=connect_app_id,
        )


class _CreateAppRequest(BaseModel):
    app_id: str = Field(..., min_length=1, max_length=64)
    name: str = Field("", max_length=128)
    version: str = Field("1.0.0", max_length=32)
    category: str = Field("interactive", max_length=32)
    description: str = Field("", max_length=1024)
    author: str = Field("user", max_length=128)
    interactive: bool | None = None
    delivery_methods: list[str] | None = None
    fabric_bindings: list[dict[str, Any]] = Field(default_factory=list)
    widgets_ir: dict[str, Any] | None = None
    set_hints: dict[str, dict[str, Any]] = Field(default_factory=dict)


class _UpdateAppRequest(BaseModel):
    name: str | None = Field(None, max_length=128)
    version: str | None = Field(None, max_length=32)
    description: str | None = Field(None, max_length=1024)
    delivery_methods: list[str] | None = None
    fabric_bindings: list[dict[str, Any]] | None = None
    widgets_ir: dict[str, Any] | None = None
    set_hints: dict[str, dict[str, Any]] | None = None


class _RemoteDisplayActionRequest(BaseModel):
    frame_seq: int = Field(1, ge=1)
    node_id: str = Field(..., min_length=1, max_length=128)
    action_id: str = Field(..., min_length=1, max_length=128)
    params: dict[str, Any] = Field(default_factory=dict)
    # Dynamic value for an explicitly declared media.seek widget action.
    # Static widget params are never interpreted as a seek position.
    value: Any = None
    session: str | None = Field(default=None, min_length=1, max_length=1024)

    @field_validator("session")
    @classmethod
    def validate_session_selector(cls, value: str | None) -> str | None:
        if value is not None and (
            not value.strip()
            or any(unicodedata.category(char) == "Cc" for char in value)
        ):
            raise ValueError("session must be non-empty and must not contain control characters")
        return value


class _RemoteWindowPlacementRequest(BaseModel):
    window_id: str = Field("main", min_length=1, max_length=128)
    display_id: str | None = Field(None, min_length=1, max_length=128)
    x: int | None = None
    y: int | None = None
    width: int | None = Field(None, ge=1)
    height: int | None = Field(None, ge=1)
    display_layout: list[dict[str, Any]] | None = None
    frame_seq: int = Field(1, ge=1)


class DisplayCapabilities(BaseModel):
    native_set: str = Field("remote-display-ir", min_length=1, max_length=64)
    width: int = Field(1080, ge=1)
    height: int = Field(1920, ge=1)
    dpi: int = Field(96, ge=1)
    input: list[str] = Field(default_factory=lambda: ["touch", "pointer", "keyboard"])
    color_scheme: str = Field("dark", min_length=1, max_length=32)


class _InstallConnectAppRequest(BaseModel):
    connect_app_id: str = Field(..., min_length=1, max_length=128)


class _ExportWidgetRequest(BaseModel):
    target: str = Field(..., min_length=1, max_length=64)
    output_dir: str = Field(..., min_length=1, max_length=4096)


def _http_err(err: OzmaAppError) -> HTTPException:
    return HTTPException(
        status_code=err.status_code,
        detail={"code": err.code, "message": err.message},
    )


def _select_runtime(
    app_id: str,
    host_scope: LogicalId | None = Query(None),
    host_resource_id: LogicalId | None = Query(None),
    instance_id: LogicalId | None = Query(None),
) -> AppInstanceRef | None:
    selectors = (host_scope, host_resource_id, instance_id)
    if all(value is None for value in selectors):
        return None
    if any(value is None for value in selectors):
        raise _http_err(OzmaAppError("provide host_scope, host_resource_id, and instance_id together"))
    if not APP_ID_RE.fullmatch(app_id):
        raise _http_err(OzmaAppError("invalid app_id", code="ozma_app.invalid_id"))
    return AppInstanceRef(
        app_id=app_id,
        host=ResourceRef(scope=host_scope, resource_id=host_resource_id),
        instance_id=instance_id,
    )


_RuntimeSelector = Annotated[AppInstanceRef | None, Depends(_select_runtime)]


def build_ozma_apps_router(
    registry: OzmaAppRegistry,
    controls: Any | None = None,
) -> APIRouter:
    """Build FastAPI router for Ozma Apps (`/api/v1/apps/*`)."""
    router = APIRouter(prefix="/api/v1/apps", tags=["apps"])

    @router.get("")
    def list_apps(
        category: str | None = Query(None),
        origin: str | None = Query(None),
        delivery: str | None = Query(None),
    ) -> dict[str, Any]:
        return {
            "apps": registry.list_apps(category=category, origin=origin, delivery=delivery),
        }

    @router.post("", status_code=201)
    def create_app(payload: _CreateAppRequest = Body(...)) -> dict[str, Any]:
        try:
            return registry.create_app(
                app_id=payload.app_id,
                name=payload.name,
                version=payload.version,
                category=payload.category,
                description=payload.description,
                author=payload.author,
                interactive=payload.interactive,
                delivery_methods=payload.delivery_methods,
                fabric_bindings=payload.fabric_bindings,
                widgets_ir=payload.widgets_ir,
                set_hints=payload.set_hints,
            ).to_dict()
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.get("/native-sets")
    def list_native_sets() -> dict[str, Any]:
        return {"native_sets": sorted(NATIVE_UI_SETS), "standard_hints": STANDARD_SET_HINTS}

    @router.get("/system-widgets/hosts")
    def list_system_widget_hosts() -> dict[str, Any]:
        return {"hosts": detect_desktop_widget_hosts()}

    @router.get("/connect/catalog")
    async def list_connect_catalog(category: str = Query("")) -> dict[str, Any]:
        try:
            return {"apps": await registry.list_connect_catalog(category=category)}
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.post("/connect/install", status_code=201)
    async def install_connect_app(payload: _InstallConnectAppRequest = Body(...)) -> dict[str, Any]:
        try:
            return (await registry.install_from_connect(payload.connect_app_id)).to_dict()
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.get("/{app_id}")
    def get_app(app_id: str) -> dict[str, Any]:
        try:
            return registry.get_app(app_id).to_dict()
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.put("/{app_id}")
    def update_app(app_id: str, payload: _UpdateAppRequest = Body(...)) -> dict[str, Any]:
        try:
            return registry.update_app(
                app_id,
                name=payload.name,
                version=payload.version,
                description=payload.description,
                delivery_methods=payload.delivery_methods,
                fabric_bindings=payload.fabric_bindings,
                widgets_ir=payload.widgets_ir,
                set_hints=payload.set_hints,
            ).to_dict()
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.delete("/{app_id}")
    def delete_app(app_id: str) -> dict[str, Any]:
        try:
            return registry.delete_app(app_id)
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.get("/{app_id}/render")
    def render_app(app_id: str, delivery: str = Query("web")) -> dict[str, Any]:
        try:
            return registry.render_app(app_id, delivery=delivery)
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.post("/{app_id}/publish")
    async def publish_app(app_id: str) -> dict[str, Any]:
        try:
            return await registry.publish_to_connect(app_id)
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.post("/{app_id}/export-widget")
    def export_widget(app_id: str, payload: _ExportWidgetRequest = Body(...)) -> dict[str, Any]:
        try:
            return registry.export_system_widget(
                app_id,
                target=payload.target,
                output_dir=payload.output_dir,
            )
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.get("/{app_id}/remote-display-ir")
    def get_remote_display_ir(
        app_id: str,
        instance: _RuntimeSelector,
        frame_seq: int = Query(1, ge=1),
        overlay_mode: str | None = Query(None),
        base_seq: int | None = Query(None, ge=1),
        binding_id: LogicalId | None = Query(None),
    ) -> dict[str, Any]:
        try:
            return registry.remote_display_ir(
                app_id,
                frame_seq=frame_seq,
                overlay_mode=overlay_mode,
                base_seq=base_seq,
                instance=instance,
                binding_id=binding_id,
            )
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.post("/{app_id}/remote-display-ir/action")
    async def post_remote_display_action(
        app_id: str,
        instance: _RuntimeSelector,
        payload: _RemoteDisplayActionRequest = Body(...),
        binding_id: LogicalId | None = Query(None),
    ) -> dict[str, Any]:
        try:
            if instance is not None or binding_id is not None:
                raise OzmaAppError(
                    "runtime actions require host dispatch",
                    status_code=501, code="ozma_app.runtime_actions_unavailable",
                )
            descriptor = registry.declared_control_action(
                app_id,
                node_id=payload.node_id,
                action_id=payload.action_id,
            )
            audio_control_outcome: dict[str, Any] | None = None
            if descriptor is not None:
                if controls is None:
                    raise OzmaAppError(
                        "widget audio controls are unavailable",
                        status_code=503,
                        code="ozma_app.control_unavailable",
                    )
                if descriptor.action.startswith("media."):
                    session = payload.session or descriptor.session
                    if session is None:
                        raise OzmaAppError(
                            "a media session selector is required for this widget action",
                            status_code=422,
                            code="ozma_app.media_session_required",
                        )
                    if descriptor.action == "media.seek":
                        value = payload.value
                        try:
                            normalized_value = float(value)
                        except (TypeError, ValueError, OverflowError):
                            normalized_value = math.nan
                        if (
                            not isinstance(value, (int, float))
                            or isinstance(value, bool)
                            or not math.isfinite(normalized_value)
                            or not 0.0 <= normalized_value <= 1.0
                        ):
                            raise OzmaAppError(
                                "media.seek requires an invocation value in the normalized range 0..1",
                                status_code=422,
                                code="ozma_app.invalid_media_seek_value",
                            )
                        action_value: Any = normalized_value
                    else:
                        # ControlManager's media command contract takes its
                        # session selector as the action value.
                        action_value = session
                    outcome = await controls._execute_action(
                        descriptor.action,
                        descriptor.target,
                        action_value,
                        session=session,
                    )
                    if isinstance(outcome, dict) and outcome.get("ok") is False:
                        raise OzmaAppError(
                            str(outcome.get("detail") or "Media command was not accepted"),
                            status_code=int(outcome.get("status_code") or 502),
                            code=str(outcome.get("code") or "ozma_app.media_control_failed"),
                        )
                    if isinstance(outcome, dict):
                        audio_control_outcome = outcome
                else:
                    # Endpoint/stream/route selectors are trusted only from the
                    # server-owned widget descriptor, never invocation text.
                    selector = descriptor.selector
                    if selector is None:
                        raise OzmaAppError(
                            "an audio object selector is required for this widget action",
                            status_code=422,
                            code="ozma_app.audio_selector_required",
                        )
                    action_value = payload.value
                    if descriptor.action == "audio.route.channel_map":
                        if payload.value is not None:
                            raise OzmaAppError(
                                "audio.route.channel_map does not accept invocation values; use its declared channel_map",
                                status_code=422,
                                code="ozma_app.invalid_route_channel_map_value",
                            )
                        action_value = None
                    elif (
                        descriptor.action.endswith(".volume")
                        or descriptor.action.endswith(".gain")
                        or descriptor.action == "audio.mix_bus.master_gain"
                    ):
                        try:
                            normalized_value = float(action_value)
                        except (TypeError, ValueError, OverflowError):
                            normalized_value = math.nan
                        if (
                            not isinstance(action_value, (int, float))
                            or isinstance(action_value, bool)
                            or not math.isfinite(normalized_value)
                            or not 0.0 <= normalized_value <= 1.0
                        ):
                            raise OzmaAppError(
                                "audio volume/gain actions require an invocation value in the normalized range 0..1",
                                status_code=422,
                                code="ozma_app.invalid_audio_volume_value",
                            )
                        action_value = normalized_value
                    elif descriptor.action.endswith(".mute"):
                        if action_value is None:
                            action_value = descriptor.muted
                        if not isinstance(action_value, bool):
                            raise OzmaAppError(
                                "audio mute actions require an explicit boolean value",
                                status_code=422,
                                code="ozma_app.invalid_audio_mute_value",
                            )
                    static_action_fields = {}
                    if descriptor.destination_id is not None:
                        static_action_fields["destination_id"] = descriptor.destination_id
                    if descriptor.channel_map is not None:
                        static_action_fields["channel_map"] = descriptor.channel_map
                    outcome = await controls._execute_action(
                        descriptor.action,
                        descriptor.target,
                        action_value,
                        selector=selector,
                        **static_action_fields,
                    )
                    if isinstance(outcome, dict) and outcome.get("ok") is False:
                        raise OzmaAppError(
                            str(outcome.get("detail") or "Audio control was not accepted"),
                            status_code=int(outcome.get("status_code") or 502),
                            code=str(outcome.get("code") or "ozma_app.audio_control_failed"),
                        )
                    if isinstance(outcome, dict):
                        audio_control_outcome = outcome
            response = registry.handle_remote_display_action(
                app_id,
                frame_seq=payload.frame_seq,
                node_id=payload.node_id,
                action_id=payload.action_id,
                params=payload.params,
            )
            if audio_control_outcome is not None:
                response["control_result"] = audio_control_outcome.get("result", audio_control_outcome)
                if audio_control_outcome.get("outcome") is not None:
                    response["control_result"]["outcome"] = audio_control_outcome["outcome"]
                response["optimistic_state"]["status"] = "accepted"
            return response
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.post("/{app_id}/remote-display-ir/windows/placement")
    def move_remote_window(
        app_id: str,
        instance: _RuntimeSelector,
        payload: _RemoteWindowPlacementRequest = Body(...),
        binding_id: LogicalId | None = Query(None),
    ) -> dict[str, Any]:
        try:
            return registry.move_remote_window(
                app_id,
                window_id=payload.window_id,
                display_id=payload.display_id,
                frame_seq=payload.frame_seq,
                x=payload.x,
                y=payload.y,
                width=payload.width,
                height=payload.height,
                display_layout=payload.display_layout,
                instance=instance,
                binding_id=binding_id,
            )
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.put("/{app_id}/remote-display-ir/bindings")
    def bind_window(app_id: str, payload: PresentationBinding = Body(...)) -> PresentationBinding:
        try:
            return registry.bind_window(app_id, payload)
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.delete("/{app_id}/remote-display-ir/bindings", status_code=204)
    def unbind_window(
        app_id: str,
        instance: _RuntimeSelector,
        binding_id: LogicalId = Query(...),
    ) -> None:
        try:
            if instance is None:
                raise OzmaAppError("unbinding requires an app runtime selector")
            registry.unbind_window(app_id, instance, binding_id)
        except OzmaAppError as err:
            raise _http_err(err) from err

    @router.post("/{app_id}/negotiate")
    def negotiate_app_display(
        app_id: str,
        payload: DisplayCapabilities = Body(...),
    ) -> dict[str, Any]:
        try:
            return registry.negotiate_app(app_id, payload.model_dump())
        except OzmaAppError as err:
            raise _http_err(err) from err

    return router
