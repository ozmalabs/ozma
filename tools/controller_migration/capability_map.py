#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Shared module -> capability table for the controller migration (A1/A2-reconcile).

This module is the single source of truth for which capability owns each
controller module. ``ownership_map.py`` (A1) and ``callback_graph.py`` (A2)
import it; neither keeps its own table.

Model
-----
* ``MODULE_TABLE`` assigns every top-level controller module or package
  (``controller/<name>.py`` or ``controller/<name>/``) to exactly one owner,
  with a one-line reason. An empty reason means the plan's capability map
  names the module under that capability.
* Sub-package modules (``routing.probe``, ``gql.resolvers.nodes`` ...) inherit
  their package's owner unless ``SUBMODULE_EXCEPTIONS`` lists them.
* ``SPLITS`` lists modules that serve more than one capability today and must
  be split when they are extracted. Each split has a default owner (what
  ``capability_of`` returns), per-route owners (regex on the OpenAPI path),
  per-symbol owners (top-level names, ``Class.method`` or nested helper names)
  and per-import owners (which part of the split uses each imported module).
* ``DECISIONS`` records how the modules on which A1 and A2 disagreed were
  resolved. ``APPLIED_RESOLUTIONS`` records A2 reassignments that are now part
  of the table.

Run as a script, it reads the A1/A2 outputs, computes the final capability
dependency graph and gate, and writes ``docs/controller-migration/
capability-map.{json,md}``::

    python3 tools/controller_migration/capability_map.py           # write
    python3 tools/controller_migration/capability_map.py --check   # exit 1 if stale
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CONTROLLER = REPO / "controller"
OUT_DIR = REPO / "docs" / "controller-migration"
PINNED_OPENAPI = REPO / "docs" / "openapi-controller.json"
WORKING_OPENAPI = OUT_DIR / "openapi-working-tree.json"
OUT_JSON = OUT_DIR / "capability-map.json"
OUT_MD = OUT_DIR / "capability-map.md"
TOOLS = Path(__file__).resolve().parent
GENERATORS = (
    "tools/controller_migration/capability_map.py",
    "tools/controller_migration/ownership_map.py",
    "tools/controller_migration/callback_graph.py",
    "tools/controller_migration/openapi_working_tree.py",
    "scripts/gen-controller-openapi.py",
)

CORE = "core"
CAPABILITIES: tuple[str, ...] = (
    "nodes-proxy", "input", "audio", "video-streams", "screens",
    "control-surfaces", "discovery", "mesh-connect", "automation",
    "observability", "remote-access", "rpa-vision", "power-devices", "media",
    "cameras", "voice", "home-iot", "broadcast", "msp-it",
    "security-filtering", "identity-services", "storage-backup",
    "network-services", "grid", "plugins",
)
ALL_OWNERS: tuple[str, ...] = (CORE,) + CAPABILITIES

P = ""  # reason placeholder: module is named in the plan's capability map

# ---------------------------------------------------------------------------
# Module / package -> (owner, reason).  One row per top-level module or package.
# ---------------------------------------------------------------------------
MODULE_TABLE: dict[str, tuple[str, str]] = {
    # --- core: only what every capability needs and must have one owner ---
    "api": (CORE, "route aggregator (edge); route ownership is per path in the A1 map"),
    "api_models": (CORE, "response models shared by the edge"),
    "api_origin": (CORE, P),
    "app_identity": (CORE, P),
    "audit_log": (CORE, P),
    "auth": (CORE, P),
    "build_info": (CORE, "controller version/edition read by health; imports nothing"),
    "component_manager": (CORE, "capability host (manifest, refcount, hot update)"),
    "config": (CORE, P),
    "gql": (CORE, P),
    "graphql_api": (CORE, "GraphQL aggregator (plan: gql/ in core)"),
    "key_at_rest": (CORE, P),
    "key_store": (CORE, P),
    "main": (CORE, "composition root; replaced by the capability host"),
    "mcp_server": (CORE, P),
    "node_auth": (CORE, P),
    "node_names": (CORE, P),
    "node_tokens": (CORE, P),
    "permissions": (CORE, P),
    "plugin_api": (CORE, "DECISION: extension host API, superseded by the core capability host"),
    "proto_gen": (CORE, "DECISION: bindings generated from sdk/spec/proto, shared contract types"),
    "seats": (CORE, "seat grouping is node-registry data (ozmad seat broker consumer)"),
    "session": (CORE, P),
    "setup": (CORE, "setuptools packaging script, not runtime code"),
    "setup_sessions": (CORE, "DECISION: node Setup session plan, sibling of core-owned node sessions"),
    "sharing": (CORE, "cross-user resource grants are permissions data"),
    "state": (CORE, P),
    "transport": (CORE, "node AEAD transport keyed by session.py and auth"),
    "users": (CORE, P),
    # --- nodes-proxy ---
    "node_parity_client": ("nodes-proxy", "forwards commands to the ozma-node HTTP API"),
    # --- input ---
    "accessibility": ("input", "input assistance"),
    "clipboard_ring": ("input", "clipboard to nodes rides the input path"),
    "clipboard_sync": ("input", "clipboard to nodes rides the input path"),
    "edge_crossing": ("input", "pointer edge crossing between machines"),
    "hid": ("input", P),
    "keyboard_manager": ("input", P),
    "keycodes": ("input", P),
    "machine_picker": ("input", "hotkey-driven machine picker"),
    "macros": ("input", P),
    "paste_typing": ("input", P),
    "peripheral_mesh": ("input", "remote input mesh"),
    # --- audio ---
    "audio": ("audio", P),
    "audio_fabric": ("audio", "matches audio*"),
    "audio_intelligence": ("audio", "matches audio*"),
    "audio_outputs": ("audio", "matches audio*"),
    "pipewire_watcher": ("audio", P),
    "room_correction": ("audio", P),
    "vban": ("audio", P),
    "wifi_audio_receiver": ("audio", P),
    # --- video-streams ---
    "codec_manager": ("video-streams", P),
    "display_capture": ("video-streams", P),
    "edid": ("video-streams", P),
    "gpu_order": ("video-streams", "DECISION: CUDA PCI ordering for NVENC ffmpeg children (pure helper); also imported by media's media_hls"),
    "overlay_sources": ("video-streams", "DECISION: PiP video overlays composited onto the capture stream"),
    "routing": ("video-streams", "DECISION: media routing graph and ffmpeg pipelines; not needed by every capability"),
    "rtp_receiver": ("video-streams", P),
    "stream": ("video-streams", P),
    "stream_router": ("video-streams", P),
    # --- screens ---
    "app_host": ("screens", "DECISION: Ozma Apps runtime snapshots; imports ozma_apps"),
    "asset_repository": ("screens", "display assets"),
    "asset_trust": ("screens", "display asset signatures"),
    "brotli_fallback": ("screens", "WOFF2 font decoding"),
    "community_widget_runtime": ("screens", "widget IR runtime"),
    "display_client": ("screens", P),
    "display_config": ("screens", P),
    "display_import_api": ("screens", P),
    "display_import_store": ("screens", P),
    "display_importers": ("screens", "display import adapters"),
    "display_ir": ("screens", P),
    "display_protocol": ("screens", P),
    "display_runtime": ("screens", P),
    "display_topology": ("screens", P),
    "font_export": ("screens", P),
    "font_translation": ("screens", P),
    "lvgl_export": ("screens", P),
    "native_ui_sets": ("screens", "remote display IR"),
    "ozma_apps": ("screens", "widget/app definitions"),
    "screen_drivers": ("screens", P),
    "screen_manager": ("screens", P),
    "screen_server": ("screens", P),
    "screen_widgets": ("screens", P),
    "shaders_modifiers": ("screens", "display shaders"),
    "shape_extract": ("screens", "display shapes"),
    "spatial_runtime": ("screens", "split; see SPLITS"),
    "system_widgets": ("screens", P),
    "wallpaper_sources": ("screens", "display wallpapers"),
    "workspace_parity": ("screens", "zone snapping / display regions"),
    # --- control-surfaces ---
    "controls": ("control-surfaces", P),
    "evdev_surface": ("control-surfaces", "RES-01: subclasses controls.ControlSurface (plan lists it under input)"),
    "front_panel": ("control-surfaces", P),
    "gamepad": ("control-surfaces", "RES-01: GamepadSurface subclasses controls.ControlSurface (plan: input)"),
    "midi": ("control-surfaces", P),
    "osc_surface": ("control-surfaces", P),
    "streamdeck_surface": ("control-surfaces", P),
    # --- discovery ---
    "auto_configure": ("discovery", P),
    "discovery": ("discovery", P),
    "discovery_engine": ("discovery", P),
    "discovery_probes": ("discovery", P),
    "node_reconciler": ("discovery", P),
    # --- mesh-connect ---
    "connect": ("mesh-connect", P),
    "mesh_ca": ("mesh-connect", P),
    "mesh_enrollment": ("mesh-connect", P),
    "mesh_intelligence": ("mesh-connect", P),
    "mesh_network": ("mesh-connect", P),
    "mesh_revocations": ("mesh-connect", P),
    "mobile_enrollment": ("mesh-connect", "DECISION: split; default part is mobile client CA, WG IPs, enrollment"),
    "pairing": ("mesh-connect", P),
    "turn_credentials": ("mesh-connect", P),
    "wg_peering": ("mesh-connect", P),
    # --- automation ---
    "job_queue": ("automation", P),
    "macro_rules": ("automation", P),
    "maintenance": ("automation", "scheduled maintenance windows"),
    "scenarios": ("automation", P),
    "scheduler": ("automation", P),
    "trigger_fabric": ("automation", P),
    "workflow_effects": ("automation", P),
    "workflow_host": ("automation", P),
    "workspace_profiles": ("automation", "environment-reactive scenarios"),
    # --- observability ---
    "alerts": ("observability", P),
    "device_metrics": ("observability", P),
    "direct_owner_incident": ("observability", "incident store"),
    "meeting_status": ("observability", "status pass-through"),
    "messaging_bridge": ("observability", "notification channels"),
    "messaging_channels": ("observability", "notification channel adapters"),
    "metrics_export": ("observability", P),
    "network_health": ("observability", P),
    "notifications": ("observability", P),
    "sensor_descriptions": ("observability", "DECISION: renders metric values as text for dashboards and notifications"),
    "telemetry": ("observability", P),
    # --- remote-access ---
    "guacamole": ("remote-access", P),
    "remote_desktop": ("remote-access", P),
    "serial_console": ("remote-access", P),
    "ssh_bastion": ("remote-access", P),
    "term_view": ("remote-access", "terminal view"),
    "terminal": ("remote-access", P),
    "terminal_bridge": ("remote-access", P),
    "terminal_renderer": ("remote-access", P),
    # --- rpa-vision ---
    "agent_engine": ("rpa-vision", "AI agent drives OCR + HID"),
    "auto_documentation": ("rpa-vision", "screenshot SOPs"),
    "automation": ("rpa-vision", "RES-05: AutomationEngine is the HID+OCR script engine (plan: automation)"),
    "ocr_triggers": ("rpa-vision", P),
    "screen_reader": ("rpa-vision", P),
    "setup_vision": ("rpa-vision", "vision model setup"),
    "test_runner": ("rpa-vision", P),
    "testbench": ("rpa-vision", P),
    "text_capture": ("rpa-vision", P),
    "vision_providers": ("rpa-vision", P),
    # --- power-devices ---
    "bluetooth": ("power-devices", "DECISION: BlueZ adapter on the controller host; host-attached peripheral like USB"),
    "cooling_control": ("power-devices", P),
    "hardware_parity_api": ("power-devices", "DECISION: split; default part is fan curve, DDC and node triggers"),
    "monitor_control": ("power-devices", P),
    "motion": ("power-devices", "A2: drives desks, stands and actuators (plan lists motion under cameras)"),
    "twinkle_ddc": ("power-devices", P),
    "ups_monitor": ("power-devices", P),
    "wol": ("power-devices", P),
    # --- media ---
    "delivery_offers": ("media", "media renditions"),
    "jellyfin_auth": ("media", P),
    "jellyfin_catalog": ("media", P),
    "jellyfin_compat": ("media", P),
    "media_acquisition": ("media", P),
    "media_acquisition_runtime": ("media", P),
    "media_catalog_runtime": ("media", P),
    "media_contracts": ("media", P),
    "media_delivery": ("media", P),
    "media_hls": ("media", P),
    "media_identity": ("media", P),
    "media_index": ("media", P),
    "media_library": ("media", P),
    "media_migration": ("media", P),
    "media_migration_runtime": ("media", P),
    "media_optimization": ("media", P),
    "media_optimization_worker": ("media", P),
    "media_placement": ("media", P),
    "media_placement_worker": ("media", P),
    "media_router": ("media", P),
    "media_tuner": ("media", P),
    "media_workflow": ("media", P),
    "media_workflow_runtime": ("media", P),
    "voice_seerr": ("media", "NEW: Seerr search/request client; imports media_router, serves /api/v1/media/discovery/seerr"),
    # --- cameras ---
    "camera_advisor": ("cameras", P),
    "camera_connect": ("cameras", P),
    "camera_manager": ("cameras", P),
    "camera_recording": ("cameras", P),
    "doorbell": ("cameras", P),
    "mobile_camera": ("cameras", P),
    # --- voice ---
    "cognition": ("voice", "intent backends (used by the ocelot plugin)"),
    "intent_fulfillment": ("voice", "only voice_* import it"),
    "live_transcription": ("voice", P),
    "media_watch_runtime": ("voice", "RES-07: only exposes the voice movie-watch store (plan: media_*)"),
    "voice_catalog": ("voice", P),
    "voice_conversation": ("voice", P),
    "voice_display": ("voice", P),
    "voice_frigate": ("voice", P),
    "voice_home_assistant": ("voice", P),
    "voice_intent": ("voice", P),
    "voice_jellyfin": ("voice", P),
    "voice_live": ("voice", P),
    "voice_media": ("voice", P),
    "voice_pending": ("voice", P),
    "voice_preferences": ("voice", P),
    "voice_satellite": ("voice", P),
    "voice_sequences": ("voice", P),
    "voice_speech": ("voice", P),
    "voice_terminal": ("voice", P),
    # --- home-iot ---
    "ambilight": ("home-iot", P),
    "esphome_bridge": ("home-iot", P),
    "esphome_bridge_api": ("home-iot", P),
    "home_assistant_observer": ("home-iot", P),
    "iot_network": ("home-iot", P),
    "kdeconnect": ("home-iot", "phone integration (notifications, telephony)"),
    "rgb": ("home-iot", P),
    "rgb_compositor": ("home-iot", P),
    "rgb_outputs": ("home-iot", P),
    # --- broadcast ---
    "broadcast": ("broadcast", P),
    "game_streaming": ("broadcast", P),
    "gaming": ("broadcast", "Moonlight/Sunshine package"),
    "obs_studio": ("broadcast", P),
    "replay_buffer": ("broadcast", P),
    "session_recording": ("broadcast", P),
    # --- msp-it ---
    "fleet_manager": ("msp-it", "fleet kiosk/DR"),
    "itsm": ("msp-it", P),
    "license_manager": ("msp-it", P),
    "mdm_bridge": ("msp-it", P),
    "msp_dashboard": ("msp-it", P),
    "msp_portal": ("msp-it", P),
    "node_component_distribution": ("msp-it", "DECISION: signed node software delivery to the fleet"),
    "onboarding": ("msp-it", "device onboarding tasks"),
    "ota_envelope": ("msp-it", "DECISION: OTA release envelope; used only by update_manager and scripts/"),
    "provisioning": ("msp-it", P),
    "saas_management": ("msp-it", P),
    "scripts": ("msp-it", "DECISION: OTA key generation and release signing tools for update_manager"),
    "software_inventory": ("msp-it", P),
    "update_manager": ("msp-it", "DECISION: A/B appliance update; not needed by any capability"),
    # --- security-filtering ---
    "compliance_reports": ("security-filtering", P),
    "dlp": ("security-filtering", P),
    "dns_filter": ("security-filtering", P),
    "email_security": ("security-filtering", P),
    "parental_controls": ("security-filtering", P),
    "security_monitor": ("security-filtering", P),
    "threat_intelligence": ("security-filtering", P),
    # --- identity-services ---
    "idp": ("identity-services", P),
    "vaultwarden": ("identity-services", P),
    # --- storage-backup ---
    "backup_status": ("storage-backup", P),
    "cloud_backup": ("storage-backup", P),
    "cloud_drive": ("storage-backup", P),
    "file_sharing": ("storage-backup", P),
    "mesh_sync": ("storage-backup", "DECISION: peer-to-peer file sync (Syncthing replacement); builds on ozma-sync"),
    "storage_index": ("storage-backup", P),
    "zfs_manager": ("storage-backup", P),
    # --- network-services ---
    "ddns": ("network-services", P),
    "dns_verify": ("network-services", P),
    "external_publish": ("network-services", "DECISION: publishes service_proxy services; Connect is only the DNS client"),
    "failover": ("network-services", P),
    "local_proxy": ("network-services", P),
    "net_integrations": ("network-services", "network backend provisioner"),
    "network_ir": ("network-services", "network IR"),
    "network_scan": ("network-services", P),
    "router_mode": ("network-services", P),
    "service_proxy": ("network-services", P),
    "speedtest_monitor": ("network-services", P),
    "wifi_ap": ("network-services", P),
    # --- grid ---
    "grid": ("grid", P),
    # --- plugins (each plugin becomes its own third-party-origin capability) ---
    "integrations": ("plugins", "plan: integrations/* are plugins"),
    "plugins": ("plugins", P),
}

# Sub-package modules whose owner differs from their package. Inheritance is
# the rule; none of the 368 modules currently needs an exception (checked by
# validate(): every exception must name an existing module).
SUBMODULE_EXCEPTIONS: dict[str, tuple[str, str]] = {}


# ---------------------------------------------------------------------------
# Split modules
# ---------------------------------------------------------------------------

@dataclass(frozen=True)
class Split:
    default: str
    reason: str
    # (regex on OpenAPI path, owner, reason); first match wins.
    routes: tuple[tuple[str, str, str], ...] = ()
    # top-level name, "Class.method" or nested helper name -> owner.
    symbols: dict[str, str] = field(default_factory=dict)
    # imported controller module (head) -> owner(s) of the part that uses it.
    imports: dict[str, tuple[str, ...]] = field(default_factory=dict)


SPLITS: dict[str, Split] = {
    "mobile_enrollment": Split(
        default="mesh-connect",
        reason=("One router serves mobile client CA/enrollment, phone node onboarding, agent "
                "approvals, display IR and phone audio/video ingest. Each part moves to its owner; "
                "mobile device lookups become rpc to mesh-connect."),
        routes=(
            (r"^/api/v1/(agent|approvals)(/|$)", "rpa-vision", "agent approval queue"),
            (r"^/api/v1/display/ir(/|$)", "screens", "fleet display IR"),
            (r"^/api/v1/nodes/\{node_id\}/display-ir$", "screens", "node display IR"),
            (r"^/api/v1/nodes/\{node_id\}/phone-audio", "audio", "phone audio uplink/downlink"),
            (r"^/api/v1/nodes/\{node_id\}/phone-video", "cameras", "phone camera uplink/downlink"),
        ),
        symbols={
            **{s: "rpa-vision" for s in (
                "AgentApproval", "AgentApprovalQueue", "MobileEnrollmentManager.agent_queue",
                "MobileEnrollmentManager.enqueue_agent_approval",
                "MobileEnrollmentManager.list_pending_agent_approvals",
                "MobileEnrollmentManager.decide_agent_approval",
                "MobileEnrollmentManager.get_agent_status",
                "MobileEnrollmentManager.set_agent_paused")},
            **{s: "screens" for s in (
                "MobileEnrollmentManager._ir_node", "MobileEnrollmentManager.build_fleet_display_ir",
                "MobileEnrollmentManager._node_summary_card",
                "MobileEnrollmentManager._doorbell_widget_card",
                "MobileEnrollmentManager.build_node_display_ir",
                "MobileEnrollmentManager.record_display_ir_action",
                "MobileEnrollmentManager.list_display_ir_actions")},
            **{s: "audio" for s in (
                "MobileEnrollmentManager._validate_audio_frame",
                "MobileEnrollmentManager.ingest_phone_audio",
                "MobileEnrollmentManager.ingest_phone_audio_downlink",
                "MobileEnrollmentManager.get_phone_audio_downlink_latest")},
            **{s: "cameras" for s in (
                "MobileEnrollmentManager._validate_video_frame",
                "MobileEnrollmentManager.ingest_phone_video",
                "MobileEnrollmentManager.get_phone_video_latest",
                "MobileEnrollmentManager.ingest_phone_video_downlink",
                "MobileEnrollmentManager.get_phone_video_downlink_latest")},
        },
        imports={"auth": ("mesh-connect", "rpa-vision", "screens", "audio", "cameras")},
    ),
    "hardware_parity_api": Split(
        default="power-devices",
        reason=("One router mixes AHK import (automation), Ambilight/SignalRGB and node RGB graph "
                "(home-iot), node storage analysis (storage-backup) and fan curve/DDC/node triggers "
                "(power-devices). Node legs call nodes-proxy."),
        routes=(
            (r"^/api/v1/hardware-parity/ahk/", "automation", "AHK import feeds macro_rules"),
            (r"^/api/v1/hardware-parity/(ambilight|signalrgb)/", "home-iot", "RGB/ambilight engines"),
            (r"^/api/v1/hardware-parity/node/rgb/", "home-iot", "RGB graph on nodes"),
            (r"^/api/v1/hardware-parity/node/storage/", "storage-backup", "node storage analysis"),
        ),
        symbols={
            "api_ahk_import": "automation", "_AhkImportRequest": "automation",
            "api_ambilight_sample": "home-iot", "api_signalrgb_eval": "home-iot",
            "_AmbilightSampleRequest": "home-iot", "_SignalRgbRequest": "home-iot",
            "_NodeRgbGraphTarget": "home-iot", "_NodeRgbGraphPayloadRequest": "home-iot",
            "_SignalRgbGraphImportRequest": "home-iot",
            "api_node_rgb_drivers": "home-iot", "api_node_rgb_layout_get": "home-iot",
            "api_node_rgb_layout_set": "home-iot", "api_node_rgb_effect_set": "home-iot",
            "api_node_rgb_frame": "home-iot", "api_node_rgb_import": "home-iot",
            "api_node_storage_analyze": "storage-backup",
            "_NodeStorageAnalyzeRequest": "storage-backup",
        },
        imports={
            "macro_rules": ("automation",),
            "ambilight": ("home-iot",),
            "display_importers": ("home-iot",),
            "cooling_control": ("power-devices",),
            "twinkle_ddc": ("power-devices",),
            "node_parity_client": ("home-iot", "power-devices", "storage-backup"),
        },
    ),
    "spatial_runtime": Split(
        default="screens",
        reason=("Runtime adapters for window zones (screens), DDC brightness and fan curves "
                "(power-devices) and WLED/Ambilight lighting (home-iot) in one module and router."),
        routes=(
            (r"^/api/v1/spatial-runtime/display/brightness$", "power-devices", "DDC/CI brightness"),
            (r"^/api/v1/spatial-runtime/lighting/", "home-iot", "ambilight lighting adapter"),
        ),
        symbols={
            "BRIGHTNESS_BACKENDS": "power-devices", "build_brightness_command": "power-devices",
            "_BrightnessApplyRequest": "power-devices", "api_display_brightness": "power-devices",
            "_on_ddc_brightness": "power-devices", "_on_cooling": "power-devices",
            "dispatch_wled_udp": "home-iot", "_AmbilightDispatchRequest": "home-iot",
            "api_lighting_ambilight": "home-iot", "_on_ambilight": "home-iot",
        },
        imports={
            "ambilight": ("home-iot",),
            "cooling_control": ("power-devices",),
            "twinkle_ddc": ("power-devices",),
            "workspace_parity": ("screens",),
        },
    ),
}

# ---------------------------------------------------------------------------
# Decision records
# ---------------------------------------------------------------------------
# The modules on which A1 (ownership_map) and A2 (callback_graph) disagreed.
# (A1 owner, A2 owner, final owner, one-line reason with the code evidence.)
DECISIONS: dict[str, tuple[str, str, str, str]] = {
    "app_host": ("core", "screens", "screens",
                 "Imports ozma_apps.OzmaAppRegistry (screens), so core would depend on screens; "
                 "it only publishes app runtime snapshots, which not every capability needs."),
    "bluetooth": ("power-devices", "home-iot", "power-devices",
                  "Wraps bluetoothctl on the controller host (pairing, link-key migration to nodes); "
                  "host-attached peripheral like USB, routes are /api/v1/bluetooth; scenario hook is "
                  "already an event (RES-04)."),
    "external_publish": ("mesh-connect", "network-services", "network-services",
                         "Entries reference service_proxy ServiceDefinition ids and emit service.published; "
                         "Connect is only passed in to provision the subdomain (rpc to mesh-connect)."),
    "hardware_parity_api": ("power-devices", "nodes-proxy", "split (default power-devices)",
                            "Router mixes macro_rules, ambilight, display_importers, cooling_control and "
                            "twinkle_ddc; split per route (SPLITS). nodes-proxy only serves the node leg."),
    "mesh_sync": ("storage-backup", "mesh-connect", "storage-backup",
                  "Block-delta file/home-dir sync (Syncthing replacement) with no mesh imports; "
                  "routes /api/v1/mesh-sync; plan's Rust base for storage-backup is ozma-sync."),
    "mobile_enrollment": ("mesh-connect", "core", "split (default mesh-connect)",
                          "Mobile client CA, WG IP allocation and attestation are not needed by every "
                          "capability; onboard/register-phone keep their own records (no AppState "
                          "writes); other parts split per route (SPLITS)."),
    "node_component_distribution": ("msp-it", "core", "msp-it",
                                    "Fleet software delivery to nodes (/api/v1/node-components); no "
                                    "capability needs it; its asset_trust import becomes the SDK signing "
                                    "helper (RES-14)."),
    "ota_envelope": ("msp-it", "core", "msp-it",
                     "Imported only by update_manager and scripts/sign_release.py; follows update_manager."),
    "overlay_sources": ("video-streams", "screens", "video-streams",
                        "PiP RTSP/MJPEG/HLS overlays composited onto the active display capture; only "
                        "broadcast imports it; /api/v1/overlays prefix is video-streams."),
    "plugin_api": ("core", "plugins", "core",
                   "PluginManager is the extension host plugins register with; the core owns the "
                   "capability host; imports no capability. It is never constructed today (see open items)."),
    "proto_gen": ("screens", "core", "core",
                  "Generated from sdk/spec/proto (ids, capability, session, error, transport, display); "
                  "shared contract types, imports nothing; moves to the SDK Python package."),
    "routing": ("core", "video-streams", "video-streams",
                "Routing graph, intents and ffmpeg pipelines are used by state.py (RES-11 event) and "
                "media only; not needed by every capability; session.py focus switch does not use it."),
    "scripts": ("msp-it", "core", "msp-it",
                "Not in the requested list but A1/A2 disagreed: OTA key generation and release signing "
                "for update_manager; follows it."),
    "sensor_descriptions": ("observability", "screens", "observability",
                            "Maps metric values to text for dashboards, notifications and Stream Deck; "
                            "imports nothing; /api/v1/descriptions prefix is observability."),
    "setup_sessions": ("msp-it", "core", "core",
                       "SetupPlan is the native node session plan (capture track, input grants, input-owner "
                       "check) served next to /nodes/{id}/sessions, which core owns; no imports."),
    "update_manager": ("msp-it", "core", "msp-it",
                       "A/B partition update for controller appliances; no capability calls it (main.py "
                       "constructs it); core stays minimal. See open items (ozmad boot generations)."),
}

# Reassignments found during reconciliation (A1 and A2 agreed, code disagrees).
# (previous owner, final owner, reason)
NEW_REASSIGNMENTS: dict[str, tuple[str, str, str]] = {
    "voice_seerr": ("voice", "media",
                    "A Seerr (Overseerr/Jellyseerr) movie search/request client with no voice logic; it "
                    "imports media_router._norm and the working-tree route /api/v1/media/discovery/seerr "
                    "uses it, so leaving it in voice makes media -> voice -> media a cycle."),
}

# A2 resolutions whose effect is now part of MODULE_TABLE / SPLITS.
APPLIED_RESOLUTIONS: dict[str, str] = {
    "RES-01": "gamepad, evdev_surface -> control-surfaces in MODULE_TABLE",
    "RES-05": "automation -> rpa-vision in MODULE_TABLE",
    "RES-07": "media_watch_runtime -> voice in MODULE_TABLE",
    "RES-08": "hardware_parity_api split in SPLITS",
}


# ---------------------------------------------------------------------------
# Lookups
# ---------------------------------------------------------------------------

def head(module: str) -> str:
    return module.split(".")[0]


def capability_of(module: str) -> str | None:
    """Owner of a module (dotted names allowed). Split modules return their default."""
    if module in SUBMODULE_EXCEPTIONS:
        return SUBMODULE_EXCEPTIONS[module][0]
    row = MODULE_TABLE.get(head(module))
    if row is None:
        return None
    if head(module) in SPLITS:
        return SPLITS[head(module)].default
    return row[0]


def reason_of(module: str) -> str:
    if module in SUBMODULE_EXCEPTIONS:
        return SUBMODULE_EXCEPTIONS[module][1]
    row = MODULE_TABLE.get(head(module))
    return (row[1] or "plan") if row else ""


def is_split(module: str) -> bool:
    return head(module) in SPLITS


def route_capability(module: str, path: str) -> str | None:
    """Owner of ``path`` within ``module`` (route-level split), else the module owner."""
    sp = SPLITS.get(head(module))
    if sp is not None:
        for rx, cap, _why in sp.routes:
            if re.search(rx, path):
                return cap
        return sp.default
    return capability_of(module)


def symbol_capability(module: str, symbol: str) -> str | None:
    """Owner of a symbol exported by ``module``. ``symbol`` may be a comma list or
    ``module.member`` chain; the first listed name decides."""
    sp = SPLITS.get(head(module))
    if sp is None:
        return capability_of(module)
    names = [s.strip() for s in re.split(r"[,\s]+", symbol) if s.strip()]
    for nm in names:
        parts = nm.split(".")
        if parts and parts[0] == head(module):
            parts = parts[1:]
        for i in range(len(parts), 0, -1):
            key = ".".join(parts[:i])
            if key in sp.symbols:
                return sp.symbols[key]
    return sp.default


def import_consumer_capabilities(module: str, imported: str) -> tuple[str, ...]:
    """Capabilities of the parts of ``module`` that use ``imported``."""
    sp = SPLITS.get(head(module))
    if sp is None:
        c = capability_of(module)
        return (c,) if c else ()
    return sp.imports.get(head(imported), (sp.default,))


def validate(heads: set[str] | list[str], dotted: set[str] | list[str] = ()) -> list[str]:
    """Return problems: unassigned / stale rows, unknown owners, bad splits."""
    heads = set(heads)
    errs: list[str] = []
    missing = sorted(heads - set(MODULE_TABLE))
    stale = sorted(set(MODULE_TABLE) - heads)
    if missing:
        errs.append(f"modules without a row: {missing}")
    if stale:
        errs.append(f"rows without a module: {stale}")
    for m, (c, _r) in sorted(MODULE_TABLE.items()):
        if c not in ALL_OWNERS:
            errs.append(f"{m}: unknown owner {c}")
    for m in SUBMODULE_EXCEPTIONS:
        if dotted and m not in set(dotted):
            errs.append(f"exception for unknown submodule {m}")
    for m, sp in sorted(SPLITS.items()):
        if m not in MODULE_TABLE:
            errs.append(f"split {m} has no row")
        owners = {sp.default} | {c for _x, c, _y in sp.routes} | set(sp.symbols.values()) \
            | {c for cs in sp.imports.values() for c in cs}
        bad = sorted(c for c in owners if c not in ALL_OWNERS)
        if bad:
            errs.append(f"split {m}: unknown owners {bad}")
        if MODULE_TABLE.get(m, ("",))[0] != sp.default:
            errs.append(f"split {m}: table owner differs from split default")
    return errs


# ---------------------------------------------------------------------------
# Inventory (provenance of every generated output)
# ---------------------------------------------------------------------------

SKIP_PARTS = {"tests", "__pycache__", "node_modules"}


def parsed_files() -> list[Path]:
    """Every controller/ file the generators parse (A2 parses all of these; A1 a subset)."""
    return [p for p in sorted(CONTROLLER.rglob("*.py"))
            if not any(x in SKIP_PARTS for x in p.relative_to(CONTROLLER).parts)]


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git_head() -> str:
    try:
        return subprocess.run(["git", "-C", str(REPO), "rev-parse", "HEAD"], check=True,
                              capture_output=True, text=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def inventory() -> dict:
    files = [(p.relative_to(REPO).as_posix(), sha256_file(p)) for p in parsed_files()]
    blob = "".join(f"{path}\t{digest}\n" for path, digest in sorted(files)).encode()
    gens = {g: (sha256_file(REPO / g) if (REPO / g).exists() else None) for g in GENERATORS}
    return {
        "ozma_head": git_head(),
        "controller_files": len(files),
        "controller_inventory_sha256": hashlib.sha256(blob).hexdigest(),
        "inventory_method": "sha256 over sorted lines '<repo-relative path>\\t<sha256>\\n' of every "
                            "controller/**/*.py outside tests/, __pycache__/, node_modules/ "
                            "(working-tree contents, including modified and untracked files)",
        "openapi_pinned_sha256": sha256_file(PINNED_OPENAPI) if PINNED_OPENAPI.exists() else None,
        "openapi_working_tree_sha256": sha256_file(WORKING_OPENAPI) if WORKING_OPENAPI.exists() else None,
        "generator_sha256": gens,
    }


# ---------------------------------------------------------------------------
# Final dependency graph and gate (reads the A1 and A2 outputs)
# ---------------------------------------------------------------------------

def sccs(g: dict[str, set[str]]) -> list[list[str]]:
    index: dict[str, int] = {}
    low: dict[str, int] = {}
    stack: list[str] = []
    on: set[str] = set()
    out: list[list[str]] = []
    counter = [0]

    def strong(v: str) -> None:
        index[v] = low[v] = counter[0]
        counter[0] += 1
        stack.append(v)
        on.add(v)
        for w in sorted(g.get(v, ())):
            if w not in index:
                strong(w)
                low[v] = min(low[v], low[w])
            elif w in on:
                low[v] = min(low[v], index[w])
        if low[v] == index[v]:
            comp = []
            while True:
                w = stack.pop()
                on.discard(w)
                comp.append(w)
                if w == v:
                    break
            if len(comp) > 1 or v in g.get(v, ()):
                out.append(sorted(comp))

    for v in sorted(set(g) | {w for ws in g.values() for w in ws}):
        if v not in index:
            strong(v)
    return sorted(out)


def layers(g: dict[str, set[str]]) -> list[list[str]]:
    depth: dict[str, int] = {}

    def d(v: str) -> int:
        if v not in depth:
            depth[v] = 0 if not g.get(v) else 1 + max(d(w) for w in sorted(g[v]))
        return depth[v]

    for v in CAPABILITIES:
        d(v)
    out: dict[int, list[str]] = defaultdict(list)
    for v in CAPABILITIES:
        out[depth[v]].append(v)
    return [sorted(out[k]) for k in sorted(out)]


def build() -> dict:
    own = json.loads((OUT_DIR / "ownership-map.json").read_text())
    cbg = json.loads((OUT_DIR / "callback-graph.json").read_text())
    inv = inventory()

    # Final edges: consumer -> producer, with the evidence that created each.
    deps: dict[str, dict[str, list[str]]] = {c: {} for c in CAPABILITIES}

    def add(c: str, p: str, why: str) -> None:
        if c == p or c == CORE or p == CORE:
            return
        deps[c].setdefault(p, [])
        if why not in deps[c][p]:
            deps[c][p].append(why)

    for c, ps in cbg["graph"]["resolved"].items():
        for p in ps:
            add(c, p, "A2 code")
    plan = cbg["graph"]["plan"]
    for c, ps in cbg["graph"]["corrected_table"].items():
        for p in ps:
            if p in plan.get(c, []) and p not in cbg["graph"]["resolved"].get(c, []):
                add(c, p, "plan target")
    core_out: list[dict] = []
    for path, v in sorted(own["paths"].items()):
        res = v.get("resolution")
        if not res:
            continue
        for callee, kind in sorted(res["kinds"].items()):
            if kind != "rpc":
                continue
            if v["owner"] == CORE:
                core_out.append({"path": path, "callee": callee})
            add(v["owner"], callee, "A1 route rpc")

    for e in own["handlers_not_in_openapi"]:
        for callee in e.get("calls_into", []):
            if e["owner"] == CORE:
                core_out.append({"path": e["path"], "callee": callee})
            add(e["owner"], callee, "A1 non-OpenAPI handler")

    graph = {c: set(ps) for c, ps in deps.items()}
    cycles = sccs(graph)
    a2_gate = cbg["gate"]
    module_problems = validate(own["modules"].keys())
    union_paths = own["openapi"]["union_paths"]
    owned = own["summary"]["paths_with_one_owner"]
    gate = {
        "union_paths": union_paths,
        "union_paths_with_one_owner": owned,
        "modules": len(cbg["modules"]),
        "modules_unassigned": len(cbg["unassigned_modules"]),
        "module_table_problems": module_problems,
        "split_modules": sorted(SPLITS),
        "final_graph_cycles": cycles,
        "a2_resolved_cycles": a2_gate["resolved_sccs"],
        "a2_unresolved_core_inversions": a2_gate["unresolved_core_inversions"],
        "core_owned_paths_with_rpc_to_capability": core_out,
    }
    gate["pass"] = (owned == union_paths and not gate["modules_unassigned"] and not module_problems
                    and not cycles and not gate["a2_resolved_cycles"]
                    and not gate["a2_unresolved_core_inversions"] and not core_out
                    and bool(a2_gate["pass"]) and bool(own["summary"]["gate_pass"]))

    by_cap: dict[str, list[str]] = defaultdict(list)
    for m in sorted(MODULE_TABLE):
        by_cap[MODULE_TABLE[m][0]].append(m)
    sub_counts: dict[str, int] = defaultdict(int)
    for m in cbg["modules"]:
        sub_counts[head(m)] += 1

    plan_rows = {c: sorted(plan.get(c, [])) for c in CAPABILITIES}
    return {
        "generator": "tools/controller_migration/capability_map.py",
        "inventory": inv,
        "gate": gate,
        "capabilities": list(ALL_OWNERS),
        "module_table": {m: {"capability": c, "reason": r or "plan",
                             "modules_including_submodules": sub_counts.get(m, 0),
                             **({"split": True} if m in SPLITS else {})}
                         for m, (c, r) in sorted(MODULE_TABLE.items())},
        "submodule_exceptions": {m: {"capability": c, "reason": r}
                                 for m, (c, r) in sorted(SUBMODULE_EXCEPTIONS.items())},
        "splits": {m: {"default": sp.default, "reason": sp.reason,
                       "routes": [{"regex": rx, "capability": c, "reason": why} for rx, c, why in sp.routes],
                       "symbols": dict(sorted(sp.symbols.items())),
                       "imports": {k: list(v) for k, v in sorted(sp.imports.items())}}
                   for m, sp in sorted(SPLITS.items())},
        "decisions": {m: {"a1": a1, "a2": a2, "final": fin, "reason": why}
                      for m, (a1, a2, fin, why) in sorted(DECISIONS.items())},
        "new_reassignments": {m: {"from": a, "to": b, "reason": why}
                              for m, (a, b, why) in sorted(NEW_REASSIGNMENTS.items())},
        "applied_resolutions": APPLIED_RESOLUTIONS,
        "modules_by_capability": {c: by_cap.get(c, []) for c in ALL_OWNERS},
        "dependencies": {c: {p: deps[c][p] for p in sorted(deps[c])} for c in CAPABILITIES},
        "plan_dependencies": plan_rows,
        "layers": layers(graph) if not cycles else [],
        "path_counts": own["summary"]["paths_per_owner"],
        "openapi": own["openapi"],
        "a2_events": cbg["graph"]["events"],
    }


def render_md(r: dict) -> str:
    g = r["gate"]
    inv = r["inventory"]
    L: list[str] = []
    w = L.append
    w("# Controller capability map (A1/A2 reconciled)")
    w("")
    w("Generated by `tools/controller_migration/capability_map.py` from the shared table in that "
      "file and the outputs of `ownership_map.py` (A1) and `callback_graph.py` (A2). Do not edit by "
      "hand. Machine-readable: `capability-map.json`.")
    w("")
    w("Regenerate in this order (each step reads the previous output):")
    w("")
    w("```")
    w("python3 tools/controller_migration/openapi_working_tree.py")
    w("python3 tools/controller_migration/callback_graph.py")
    w("python3 tools/controller_migration/ownership_map.py")
    w("python3 tools/controller_migration/capability_map.py")
    w("python3 tools/controller_migration/capability_map.py --check   # fails if inputs changed")
    w("```")
    w("")
    w("## Inventory")
    w("")
    w(f"- ozma HEAD: `{inv['ozma_head']}` (the working tree has uncommitted changes; the hash below "
      "covers them).")
    w(f"- Controller files parsed: {inv['controller_files']}; inventory SHA-256: "
      f"`{inv['controller_inventory_sha256']}`.")
    w(f"- Method: {inv['inventory_method']}.")
    w(f"- `docs/openapi-controller.json` SHA-256: `{inv['openapi_pinned_sha256']}`.")
    w(f"- `docs/controller-migration/openapi-working-tree.json` SHA-256: "
      f"`{inv['openapi_working_tree_sha256']}`.")
    w("- Generators:")
    for k, v in inv["generator_sha256"].items():
        w(f"  - `{k}`: `{v}`")
    w("")
    w("## Gate")
    w("")
    oa = r["openapi"]
    w(f"Result: **{'PASS' if g['pass'] else 'FAIL'}**.")
    w("")
    w(f"- OpenAPI union: {g['union_paths']} paths ({oa['pinned_paths']} pinned, "
      f"{oa['working_tree_only_paths']} working-tree-only, {oa['pinned_not_in_working_tree']} pinned "
      f"paths absent from the working tree). Paths with exactly one owner: "
      f"{g['union_paths_with_one_owner']}.")
    w(f"- Modules: {g['modules']} (incl. sub-package modules); unassigned: {g['modules_unassigned']}; "
      f"table problems: {len(g['module_table_problems'])}; explicit splits: "
      + ", ".join(f"`{m}`" for m in g["split_modules"]) + ".")
    w(f"- Final capability dependency graph cycles: {len(g['final_graph_cycles'])}"
      + (f" ({g['final_graph_cycles']})" if g["final_graph_cycles"] else "") + ".")
    w(f"- Core -> capability: {g['a2_unresolved_core_inversions']} unresolved code edges (A2), "
      f"{len(g['core_owned_paths_with_rpc_to_capability'])} core-owned routes needing rpc to a "
      "capability (A1). Core-owned routes that reach capabilities use events, core extension points "
      "or the aggregator pattern instead (see `ownership-map.md`).")
    w("")
    w("## Final module table by capability")
    w("")
    w("One row per top-level module or package; sub-package modules inherit (no exceptions are "
      "needed). `plan` means the plan's capability map names the module there. Rows marked "
      "DECISION are the reconciled disagreements below; RES-xx rows apply A2 resolutions.")
    w("")
    for c in r["capabilities"]:
        mods = r["modules_by_capability"].get(c, [])
        w(f"### {c} ({len(mods)} rows, {r['path_counts'].get(c, 0)} union paths)")
        w("")
        w("| Module | Reason |")
        w("|---|---|")
        for m in mods:
            row = r["module_table"][m]
            n = row["modules_including_submodules"]
            label = f"`{m}`" + (f" ({n} modules)" if n > 1 else "") + (" **split**" if row.get("split") else "")
            w(f"| {label} | {row['reason']} |")
        w("")
    w("## Split modules")
    w("")
    for m, sp in r["splits"].items():
        w(f"### `{m}` (default {sp['default']})")
        w("")
        w(sp["reason"])
        w("")
        w("| Route regex | Owner | Reason |")
        w("|---|---|---|")
        for x in sp["routes"]:
            w(f"| `{x['regex']}` | {x['capability']} | {x['reason']} |")
        w("")
        by: dict[str, list[str]] = defaultdict(list)
        for s, c in sp["symbols"].items():
            by[c].append(s)
        w("Symbols moving out of the default: " + "; ".join(
            f"{c}: " + ", ".join(f"`{s}`" for s in sorted(ss)) for c, ss in sorted(by.items())) + ".")
        w("")
        w("Imports by part: " + "; ".join(f"`{k}` -> {', '.join(v)}" for k, v in sp["imports"].items()) + ".")
        w("")
    w("## Reconciled A1/A2 disagreements")
    w("")
    w("| Module | A1 | A2 | Final | Reason |")
    w("|---|---|---|---|---|")
    for m, d in r["decisions"].items():
        w(f"| `{m}` | {d['a1']} | {d['a2']} | **{d['final']}** | {d['reason']} |")
    w("")
    w("Reassignment found during reconciliation (A1 and A2 agreed; code evidence disagrees):")
    w("")
    w("| Module | Was | Final | Reason |")
    w("|---|---|---|---|")
    for m, d in r["new_reassignments"].items():
        w(f"| `{m}` | {d['from']} | **{d['to']}** | {d['reason']} |")
    w("")
    w("A2 resolutions applied in the table: "
      + "; ".join(f"{k}: {v}" for k, v in r["applied_resolutions"].items())
      + ". `motion` stays in power-devices (A2), not cameras (plan).")
    w("")
    w("## Final capability dependency table (replaces the plan's Lane D table)")
    w("")
    w("Consumer depends on the contracts of the producers listed. Core is implicit for every "
      "capability and depends on none. Evidence: `A2 code` = resolved hard edge (rpc, shared state, "
      "import) in `callback-graph.md`; `A1 route rpc` = a route owned by the consumer calls the "
      "producer (`ownership-map.md`); `A1 non-OpenAPI handler` = same for a registered handler in "
      "neither OpenAPI document (Jellyfin-compatible, websocket); `plan target` = plan edge kept without code evidence. Events "
      "are not dependencies.")
    w("")
    w("| Capability | Depends on contracts of | Plan had | Evidence |")
    w("|---|---|---|---|")
    for c in CAPABILITIES:
        dd = r["dependencies"][c]
        deps_s = ", ".join(dd) or "none (root)"
        ev = "; ".join(f"{p}: {', '.join(v)}" for p, v in dd.items()) or "-"
        planned = ", ".join(r["plan_dependencies"].get(c, [])) or "none"
        w(f"| {c} | {deps_s} | {planned} | {ev} |")
    w("")
    if r["layers"]:
        w("Layers (each capability depends only on earlier layers):")
        w("")
        for i, layer in enumerate(r["layers"]):
            w(f"{i}. " + ", ".join(layer))
        w("")
    w("## Items that need a human decision")
    w("")
    for item in OPEN_ITEMS:
        w(f"- {item}")
    w("")
    return "\n".join(L)


OPEN_ITEMS: tuple[str, ...] = (
    "**`routing/` owner.** The graph models video, audio, HID, RGB, power and data ports, so "
    "video-streams is a fit by current use (state.py and media only), not by scope. A dedicated "
    "`routing` capability is the alternative; it would add a 26th capability and a K-x node.",
    "**Controller self-update (`update_manager`, `ota_envelope`, `scripts/`).** Placed in msp-it. "
    "On OzmaOS this overlaps ozmad boot generations; a separate `system-update` capability, or "
    "delegating to ozmad, are the alternatives. The post-boot health check must not depend on a "
    "Tier 4 capability being healthy.",
    "**`plugin_api.PluginManager` is never constructed** (no caller in controller/). Confirm whether "
    "the startup-plugin path is live; if not, the 7 in-tree plugins only need the capability "
    "manifest adapter (B2), not a port of plugin_api.",
    "**Phone nodes outside the core registry.** `/api/v1/nodes/onboard` and `/register-phone` "
    "(mobile_enrollment, now mesh-connect) store onboarded/phone nodes in mobile_enrollment's own "
    "state, not AppState. Decide whether they must register through core#nodes.register.",
    "**`/auth/*` OIDC endpoints moved to identity-services.** They already return 404 unless the IdP "
    "is enabled; local login stays at core `/api/v1/auth/token`. With identity-services stopped they "
    "would return the capability-unavailable 503 instead of 404.",
    "**`setup_sessions` in core.** Kept with core-owned node sessions and input ownership; if the "
    "core should not hold native Setup planning, it moves with `/nodes/{id}/sessions*` to a session "
    "capability.",
    "**`bluetooth` (power-devices vs home-iot).** Both are defensible; chosen by host-attached "
    "hardware. Revisit if Bluetooth grows phone/IoT integration beyond BlueZ device management.",
    "**Agent approvals in mobile_enrollment.** Assigned to rpa-vision (A1), but `AgentApprovalQueue` "
    "is not referenced by agent_engine; confirm which agent it gates (phone-side agent vs controller "
    "AI agent).",
    "**Jellyfin-compatible routes (87) and other routes registered only when optional runtimes are "
    "passed to build_app** are absent from both OpenAPI documents (the generator calls "
    "`build_app(state, scenarios)`). They are owned in the AST handler list in `ownership-map.md` "
    "and need either generator changes or explicit manifest entries.",
)


def main() -> int:
    ap = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    ap.add_argument("--check", action="store_true",
                    help="exit 1 if the controller inventory, OpenAPI inputs, generators or outputs changed")
    args = ap.parse_args()
    if args.check:
        if not OUT_JSON.exists():
            print("stale: capability-map.json missing")
            return 1
        recorded = json.loads(OUT_JSON.read_text())["inventory"]
        current = inventory()
        diffs = sorted(k for k in current if current[k] != recorded.get(k))
        res = build()
        js = json.dumps(res, indent=1, ensure_ascii=False) + "\n"
        md = render_md(res)
        stale_out = OUT_JSON.read_text() != js or OUT_MD.read_text() != md
        if diffs or stale_out:
            print(f"stale: inventory fields changed={diffs} outputs_differ={stale_out}")
            return 1
        print("up to date")
        return 0
    res = build()
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    OUT_JSON.write_text(json.dumps(res, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    OUT_MD.write_text(render_md(res), encoding="utf-8")
    g = res["gate"]
    print(f"union_paths={g['union_paths']} owned={g['union_paths_with_one_owner']} modules={g['modules']} "
          f"cycles={len(g['final_graph_cycles'])} core_rpc={len(g['core_owned_paths_with_rpc_to_capability'])} "
          f"gate={'pass' if g['pass'] else 'fail'} inventory={res['inventory']['controller_inventory_sha256'][:12]}")
    return 0 if g["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
