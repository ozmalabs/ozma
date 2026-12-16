# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Control surface abstraction — bridges physical devices (MIDI controllers,
hotkeys, web UI) to ozma actions (scenario switching, volume, mute).

Architecture:

    Physical Device          Control Surface           Ozma Action
    ─────────────────       ─────────────────         ─────────────────
    MIDI fader        ─┐    ┌─ FaderControl ────────── audio.volume
    Web UI slider     ─┤    │
                       ├──► ├─ ButtonControl ───────── scenario.activate
    MIDI button       ─┤    │
    Hotkey            ─┘    ├─ CycleControl ────────── scenario.next
                            │
                            └─ DisplayControl ──────── Scribble / WebUI label

Each ControlSurface has named controls.  Each control can be bound to an
action with optional value translation.  The ControlManager routes changes
bidirectionally: physical→action and action→physical (for motorised faders,
LEDs, displays).

Inspired by surfacepresser-run's Linker + virtual device system.
"""

from __future__ import annotations

import asyncio
import json
import logging
import math
import unicodedata
import uuid
from dataclasses import dataclass, field
from typing import Any, Callable, TYPE_CHECKING

from node_auth import node_api_headers_for_state

if TYPE_CHECKING:
    from scenarios import ScenarioManager
    from audio import AudioRouter
    from state import AppState
    from motion import MotionManager

log = logging.getLogger("ozma.controls")


def _normalized_route_gain_millidb(value: Any) -> int:
    """Map normalized fader position to the saved route's -60..+12 dB range."""
    try:
        normalized = float(value)
    except (TypeError, ValueError, OverflowError) as error:
        raise ValueError("route gain must be numeric") from error
    if (not isinstance(value, (int, float)) or isinstance(value, bool)
            or not math.isfinite(normalized) or not 0.0 <= normalized <= 1.0):
        raise ValueError("route gain must be normalized to 0..1")
    return round(-60000 + normalized * 72000)


# ── Value types ──────────────────────────────────────────────────────────────

@dataclass
class ControlBinding:
    """Maps a control to an ozma action."""

    action: str          # "scenario.activate", "scenario.next", "audio.volume", "audio.mute"
    target: str = ""     # Scenario ID, PW node name, or "@active" (follows active node)
    value: Any = None    # Fixed value for buttons (e.g. scenario_id, +1/-1)
    session: str | None = None  # GSMTC selector for media commands and seek
    selector: str | None = None  # Explicit endpoint/session selector for Core Audio controls
    destination_id: str | None = None  # Stable destination Plumb ID for audio.route.output
    channel_map: list[int] | None = None  # Static channel map for audio.route.channel_map
    to_target: Callable[[Any], Any] | None = None     # e.g. MIDI 0-127 → float 0-1
    from_target: Callable[[Any], Any] | None = None   # e.g. float 0-1 → MIDI 0-127

    def __post_init__(self) -> None:
        if self.destination_id is not None and (
            not isinstance(self.destination_id, str)
            or not self.destination_id.strip()
            or len(self.destination_id.encode("utf-8")) > 128
            or any(unicodedata.category(char) == "Cc" for char in self.destination_id)
        ):
            raise ValueError("destination_id must be a stable Plumb ID of at most 128 UTF-8 bytes")
        if self.destination_id is not None and self.action != "audio.route.output":
            raise ValueError("destination_id is only valid for audio.route.output")
        if self.action == "audio.route.output" and self.destination_id is None:
            raise ValueError("audio.route.output requires a stable destination Plumb ID")
        if self.channel_map is not None and (
            not isinstance(self.channel_map, list)
            or not 1 <= len(self.channel_map) <= 8
            or any(
                not isinstance(index, int) or isinstance(index, bool) or not 0 <= index <= 7
                for index in self.channel_map
            )
        ):
            raise ValueError("channel_map must contain 1 to 8 integer source indices from 0 to 7")
        if self.channel_map is not None and self.action != "audio.route.channel_map":
            raise ValueError("channel_map is only valid for audio.route.channel_map")
        if self.action == "audio.route.channel_map" and self.channel_map is None:
            raise ValueError("audio.route.channel_map requires a static channel_map")


@dataclass
class Control:
    """A named control on a surface with optional binding."""

    name: str
    surface_id: str
    binding: ControlBinding | None = None
    value: Any = None            # Current value
    lockout: bool = False        # True while user is physically touching (prevents feedback)

    # Called by ControlManager when the bound action's value changes externally.
    # The surface implementation overrides this to update hardware (e.g. move fader).
    on_feedback: Callable[[Any], None] | None = None


@dataclass
class DisplayControl:
    """A named display element on a surface."""

    name: str
    surface_id: str
    binding: str = ""            # What to display: "@active.name", "@active.color", etc.
    value: str = ""

    # Called when display content should update.
    on_update: Callable[[str, str | None], None] | None = None  # (text, color)


@dataclass
class EventTriggerRule:
    """Fires an ozma action when a broadcast event matches type and optional filters.

    Example — switch to Matt's workstation when face recognised at front door:
        EventTriggerRule(
            event_type="frigate.person_recognized",
            filters={"person": "Matt", "camera": "front_door"},
            action="scenario.activate",
            value="matt-workstation",
        )

    Filters are AND-matched: every key in ``filters`` must equal the corresponding
    value in the event dict.  Omit ``filters`` to match all events of that type.
    """

    event_type: str                                  # e.g. "frigate.person_recognized"
    action: str                                      # e.g. "scenario.activate"
    rule_id: str = field(default_factory=lambda: uuid.uuid4().hex[:8])
    filters: dict[str, Any] = field(default_factory=dict)
    target: str = ""
    value: Any = None                                # fixed value; None → pass event data


class ControlSurface:
    """
    A physical or virtual device with named controls and displays.

    Subclassed by MidiSurface, HotkeySurface, etc.
    """

    def __init__(self, surface_id: str) -> None:
        self.id = surface_id
        self.controls: dict[str, Control] = {}
        self.displays: dict[str, DisplayControl] = {}

    async def start(self) -> None:
        """Start the surface (open device, etc.)."""

    async def stop(self) -> None:
        """Stop the surface (close device, etc.)."""

    def to_dict(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "controls": {
                name: {
                    "value": c.value,
                    "binding": c.binding.action if c.binding else None,
                    "target": c.binding.target if c.binding else None,
                    "session": c.binding.session if c.binding else None,
                    "selector": c.binding.selector if c.binding else None,
                    "destination_id": c.binding.destination_id if c.binding else None,
                    "channel_map": c.binding.channel_map if c.binding else None,
                }
                for name, c in self.controls.items()
            },
            "displays": {
                name: {"value": d.value, "binding": d.binding}
                for name, d in self.displays.items()
            },
        }


# ── Control Manager ──────────────────────────────────────────────────────────

class ControlManager:
    """
    Central registry for control surfaces.  Routes control changes to ozma
    actions and routes action feedback back to surfaces.
    """

    def __init__(
        self,
        state: "AppState",
        scenarios: "ScenarioManager",
        audio: "AudioRouter | None" = None,
        motion: "MotionManager | None" = None,
        doorbell: "Any | None" = None,
        alerts: "Any | None" = None,
    ) -> None:
        self._state = state
        self._scenarios = scenarios
        self._audio = audio
        self._motion = motion
        self._doorbell = doorbell
        self._alerts = alerts
        self._surfaces: dict[str, ControlSurface] = {}
        self._action_lock = asyncio.Lock()
        self._trigger_rules: list[EventTriggerRule] = []
        self._rust_driver_reader: asyncio.StreamReader | None = None
        self._rust_driver_task: asyncio.Task | None = None
        self._rust_driver_reader: asyncio.StreamReader | None = None
        self._rust_driver_task: asyncio.Task | None = None

    def register_surface(self, surface: ControlSurface) -> None:
        self._surfaces[surface.id] = surface
        log.info("Control surface registered: %s (%d controls, %d displays)",
                 surface.id, len(surface.controls), len(surface.displays))

    async def _core_node_json(
        self,
        node: Any,
        method: str,
        path: str,
        payload: dict[str, Any] | None = None,
        *,
        timeout: float = 10.0,
        response_limit: int = 64 * 1024,
    ) -> tuple[int, dict[str, Any]] | None:
        """Use the core gateway in capability mode; None selects rollback HTTP."""
        core_request = getattr(self._state, "core_node_http", None)
        if core_request is None:
            return None
        body = json.dumps(payload).encode("utf-8") if payload is not None else None
        headers = {"Content-Type": "application/json"} if body is not None else None
        response = await core_request(
            node.id, method, path, headers=headers, body=body, timeout=timeout
        )
        raw = response.content
        if len(raw) > response_limit:
            return response.status_code, {"_oversized": True}
        try:
            decoded = json.loads(raw) if raw else {}
        except (json.JSONDecodeError, UnicodeDecodeError):
            decoded = {}
        return response.status_code, decoded if isinstance(decoded, dict) else {}

    async def start(self) -> None:
        for surface in self._surfaces.values():
            await surface.start()
        
        # Start Rust driver reader
        await self._start_rust_driver_reader()
        
        # Start Rust driver reader
        await self._start_rust_driver_reader()

    async def stop(self) -> None:
        for surface in self._surfaces.values():
            await surface.stop()
        
        # Stop Rust driver reader
        if self._rust_driver_task:
            self._rust_driver_task.cancel()
            try:
                await self._rust_driver_task
            except asyncio.CancelledError:
                pass
        
        # Stop Rust driver reader
        if self._rust_driver_task:
            self._rust_driver_task.cancel()
            try:
                await self._rust_driver_task
            except asyncio.CancelledError:
                pass

    # ── Inbound: physical control changed ────────────────────────────────────

    async def on_control_changed(
        self, surface_id: str, control_name: str, value: Any
    ) -> None:
        """Called when a physical control changes (button press, fader move, etc.)."""
        surface = self._surfaces.get(surface_id)
        if not surface:
            return
        control = surface.controls.get(control_name)
        if not control or not control.binding:
            return

        control.value = value
        binding = control.binding

        # Transform value if needed
        action_value = binding.to_target(value) if binding.to_target else value
        # For buttons with a fixed value, use that instead
        if binding.value is not None:
            action_value = binding.value

        if binding.action == "media.seek" and binding.value is not None:
            log.warning("media.seek binding requires a dynamic control value; use session for the selector")
            await self._update_active_displays()
            return

        async with self._action_lock:
            static_action_fields = {}
            if binding.destination_id is not None:
                static_action_fields["destination_id"] = binding.destination_id
            if binding.channel_map is not None:
                static_action_fields["channel_map"] = binding.channel_map
            await self._execute_action(
                binding.action,
                binding.target,
                action_value,
                session=binding.session,
                selector=binding.selector,
                **static_action_fields,
            )

    async def _start_rust_driver_reader(self) -> None:
        """Start reading control events from the Rust driver Unix socket."""
        try:
            reader, writer = await asyncio.open_unix_connection("/tmp/ozma-drivers.sock")
            self._rust_driver_reader = reader
            
            async def read_rust_events():
                try:
                    while True:
                        line = await reader.readline()
                        if not line:
                            break
                        try:
                            event = json.loads(line.decode().strip())
                            await self._handle_rust_event(event)
                        except json.JSONDecodeError:
                            log.warning("Invalid JSON from Rust driver: %s", line)
                        except Exception as e:
                            log.warning("Error handling Rust event: %s", e)
                except Exception as e:
                    log.warning("Rust driver connection error: %s", e)
                finally:
                    if self._rust_driver_reader == reader:
                        self._rust_driver_reader = None
            
            self._rust_driver_task = asyncio.create_task(read_rust_events())
            log.info("Connected to Rust driver Unix socket")
        except Exception as e:
            log.warning("Failed to connect to Rust driver: %s", e)

    async def _handle_rust_event(self, event: dict) -> None:
        """Handle an event from the Rust driver."""
        event_type = event.get("type")
        if event_type == "control_changed":
            surface_id = event.get("surface_id", "rust-driver")
            control_name = event.get("control_name")
            value = event.get("value")
            if control_name and value is not None:
                await self.on_control_changed(surface_id, control_name, value)
        # Add other event types as needed

    async def _start_rust_driver_reader(self) -> None:
        """Start reading control events from the Rust driver Unix socket."""
        try:
            reader, writer = await asyncio.open_unix_connection("/tmp/ozma-drivers.sock")
            self._rust_driver_reader = reader
            
            async def read_rust_events():
                try:
                    while True:
                        line = await reader.readline()
                        if not line:
                            break
                        try:
                            event = json.loads(line.decode().strip())
                            await self._handle_rust_event(event)
                        except json.JSONDecodeError:
                            log.warning("Invalid JSON from Rust driver: %s", line)
                        except Exception as e:
                            log.warning("Error handling Rust event: %s", e)
                except Exception as e:
                    log.warning("Rust driver connection error: %s", e)
                finally:
                    if self._rust_driver_reader == reader:
                        self._rust_driver_reader = None
            
            self._rust_driver_task = asyncio.create_task(read_rust_events())
            log.info("Connected to Rust driver Unix socket")
        except Exception as e:
            log.warning("Failed to connect to Rust driver: %s", e)

    async def _handle_rust_event(self, event: dict) -> None:
        """Handle an event from the Rust driver."""
        event_type = event.get("type")
        if event_type == "control_changed":
            surface_id = event.get("surface_id", "rust-driver")
            control_name = event.get("control_name")
            value = event.get("value")
            if control_name and value is not None:
                await self.on_control_changed(surface_id, control_name, value)
        # Add other event types as needed

    async def _execute_action(
        self,
        action: str,
        target: str,
        value: Any,
        *,
        session: str | None = None,
        selector: str | None = None,
        destination_id: str | None = None,
        channel_map: list[int] | None = None,
    ) -> Any:
        """Execute an ozma action."""
        match action:
            case "scenario.activate":
                scenario_id = str(value) if value else target
                try:
                    await self._scenarios.activate(scenario_id)
                except KeyError:
                    log.warning("scenario.activate: unknown scenario %r", scenario_id)

            case "scenario.next":
                delta = int(value) if value else 1
                await self._cycle_scenario(delta)

            case "audio.volume":
                if not self._audio:
                    return
                node_name = self._resolve_target(target)
                if node_name:
                    await self._audio.set_volume(node_name, float(value))

            case "audio.mute":
                if not self._audio:
                    return
                node_name = self._resolve_target(target)
                if node_name:
                    # If value is True (toggle), read current state and flip it
                    pw_node = self._audio.watcher.find_node(node_name) if self._audio else None
                    if value is True and pw_node:
                        await self._audio.set_mute(node_name, not pw_node.mute)
                    else:
                        await self._audio.set_mute(node_name, bool(value))

            case "audio.volume_step":
                # Increment/decrement volume by a step (e.g. +0.05 or -0.05)
                if not self._audio:
                    return
                node_name = self._resolve_target(target)
                if node_name:
                    pw_node = self._audio.watcher.find_node(node_name)
                    if pw_node:
                        new_vol = max(0.0, min(1.5, pw_node.volume + float(value)))
                        await self._audio.set_volume(node_name, new_vol)

            case (
                "audio.endpoint.volume"
                | "audio.endpoint.mute"
                | "audio.endpoint.toggle_mute"
                | "audio.stream.volume"
                | "audio.stream.mute"
                | "audio.stream.toggle_mute"
                | "audio.route.gain"
                | "audio.route.output"
                | "audio.route.channel_map"
                | "audio.route.mute"
                | "audio.route.toggle_mute"
                | "audio.route.enable"
                | "audio.route.disable"
            ):
                if action.startswith("audio.route."):
                    static_action_fields = {}
                    if destination_id is not None:
                        static_action_fields["destination_id"] = destination_id
                    if channel_map is not None:
                        static_action_fields["channel_map"] = channel_map
                    return await self._proxy_saved_route_control(
                        target,
                        selector,
                        action,
                        value,
                        **static_action_fields,
                    )
                return await self._proxy_audio_object_control(
                    target,
                    selector,
                    action,
                    value,
                )

            case "audio.mix_bus.master_gain" | "audio.mix_bus.mute":
                return await self._proxy_saved_mix_bus_control(target, selector, action, value)

            case (
                "media.play"
                | "media.pause"
                | "media.toggle_play_pause"
                | "media.next"
                | "media.previous"
            ):
                # Keep the legacy fixed `value` selector working, while making
                # media commands use the same explicit selector field as seek.
                session_id = session if session is not None else str(value or "")
                return await self._proxy_media_command(
                    target, session_id, action.split(".", 1)[1]
                )

            case "media.seek":
                return await self._proxy_media_seek(target, session, value)

            case "motion.move":
                # target format: "device_id:axis" e.g. "crane:pan"
                if not self._motion:
                    return
                parts = target.split(":", 1)
                if len(parts) == 2:
                    await self._motion.move(parts[0], parts[1], float(value))

            case "motion.stop":
                if not self._motion:
                    return
                parts = target.split(":", 1)
                device_id = parts[0] if parts else ""
                axis = parts[1] if len(parts) > 1 else None
                if device_id:
                    await self._motion.stop_axis(device_id, axis)

            case "motion.preset":
                if not self._motion:
                    return
                # target = device_id, value = preset_name
                await self._motion.go_to_preset(target, str(value))

            case "power.on" | "power.off" | "power.reset" | "power.cycle" | "power.force-off":
                power_action = action.split(".", 1)[1]
                node_name = self._resolve_target(target)
                if node_name:
                    await self._proxy_power(node_name, power_action)

            case "alert.acknowledge":
                # Acknowledge an alert (primary action — Answer for doorbell, OK for timer).
                # target or value = alert_id; empty = most recent active alert.
                if self._alerts:
                    await self._alerts.acknowledge(str(value or target or ""))
                elif self._doorbell:
                    # Compat: fall through to doorbell if no alert manager
                    await self._doorbell.answer(str(value or target or ""))

            case "alert.dismiss":
                # Dismiss an alert (secondary action).
                if self._alerts:
                    await self._alerts.dismiss(str(value or target or ""))
                elif self._doorbell:
                    await self._doorbell.dismiss(str(value or target or ""))

            # Kept for backwards compatibility with existing control bindings
            case "doorbell.answer":
                if self._alerts:
                    await self._alerts.acknowledge(str(value or target or ""))
                elif self._doorbell:
                    await self._doorbell.answer(str(value or target or ""))

            case "doorbell.dismiss":
                if self._alerts:
                    await self._alerts.dismiss(str(value or target or ""))
                elif self._doorbell:
                    await self._doorbell.dismiss(str(value or target or ""))

            case _:
                log.debug("Unknown action: %s", action)

    async def _proxy_saved_route_control(
        self,
        target: str,
        selector: str | None,
        action: str,
        value: Any,
        *,
        destination_id: str | None = None,
        channel_map: list[int] | None = None,
    ) -> dict[str, Any]:
        """Persist gain/mute for one saved route; this does not apply routing."""
        import urllib.error
        import urllib.parse
        import urllib.request

        try:
            selector_bytes = len(selector.encode("utf-8")) if isinstance(selector, str) else 0
        except UnicodeEncodeError:
            selector_bytes = 129
        if (not isinstance(selector, str) or not selector.strip() or selector_bytes > 128
                or any(unicodedata.category(char) == "Cc" for char in selector)):
            return {"ok": False, "status_code": 422, "code": "audio-route-selector-invalid", "detail": "saved route actions require an explicit route ID selector"}
        if action in {"audio.route.enable", "audio.route.disable"}:
            body = {"enabled": action == "audio.route.enable"}
        elif action == "audio.route.output":
            try:
                destination_bytes = len(destination_id.encode("utf-8")) if isinstance(destination_id, str) else 0
            except UnicodeEncodeError:
                destination_bytes = 129
            if (
                not isinstance(destination_id, str)
                or not destination_id.strip()
                or destination_bytes > 128
                or any(unicodedata.category(char) == "Cc" for char in destination_id)
            ):
                return {"ok": False, "status_code": 422, "code": "audio-route-destination-invalid", "detail": "route output action requires an explicit stable destination Plumb ID"}
            body = {"destination_id": destination_id}
        elif action == "audio.route.channel_map":
            if (
                not isinstance(channel_map, list)
                or not 1 <= len(channel_map) <= 8
                or any(
                    not isinstance(index, int)
                    or isinstance(index, bool)
                    or not 0 <= index <= 7
                    for index in channel_map
                )
            ):
                return {"ok": False, "status_code": 422, "code": "audio-route-channel-map-invalid", "detail": "route channel map requires 1 to 8 static integer indices from 0 to 7"}
            body = {"channel_map": channel_map}
        elif action == "audio.route.gain":
            try:
                gain_millidb = _normalized_route_gain_millidb(value)
            except ValueError:
                return {"ok": False, "status_code": 422, "code": "audio-route-gain-invalid", "detail": "route gain requires a normalized value in 0..1"}
            body = {"gain_millidb": gain_millidb}
        elif action == "audio.route.mute":
            if not isinstance(value, bool):
                return {"ok": False, "status_code": 422, "code": "audio-route-mute-invalid", "detail": "route mute requires an explicit boolean"}
            body = {"muted": value}
        elif action == "audio.route.toggle_mute":
            body = None
        else:
            return {"ok": False, "status_code": 422, "code": "audio-route-action-invalid", "detail": "unsupported saved route control"}

        node = self._state.get_active_node() if target == "@active" else next(
            (candidate for candidate in self._state.nodes.values()
             if candidate.id == target or candidate.id.split(".", 1)[0] == target),
            None,
        )
        if not node or not node.api_port:
            return {"ok": False, "status_code": 503, "code": "audio-node-unavailable", "detail": "saved route target node is unavailable"}
        host = f"[{node.host}]" if ":" in node.host and not node.host.startswith("[") else node.host
        base_url = f"http://{host}:{node.api_port}"
        headers = node_api_headers_for_state(node, self._state)
        path = "/audio/routing-intent"
        route_path = f"/audio/routing-intent/{urllib.parse.quote(selector, safe='')}/controls"

        def request_json(method: str, url_path: str, payload: dict[str, Any] | None = None):
            request_headers = dict(headers)
            data = None
            if payload is not None:
                request_headers["Content-Type"] = "application/json"
                data = json.dumps(payload).encode("utf-8")
            request = urllib.request.Request(base_url + url_path, data=data, headers=request_headers, method=method)
            try:
                response = urllib.request.urlopen(request, timeout=10)
            except urllib.error.HTTPError as error:
                response = error
            with response:
                raw = response.read(256 * 1024 + 1)
                if len(raw) > 256 * 1024:
                    return response.code, {"_oversized": True}
                try:
                    decoded = json.loads(raw) if raw else {}
                except (json.JSONDecodeError, UnicodeDecodeError):
                    decoded = {}
                return response.code, decoded if isinstance(decoded, dict) else {}

        async def request_node(method: str, url_path: str, payload: dict[str, Any] | None = None):
            result = await self._core_node_json(
                node, method, url_path, payload, response_limit=256 * 1024
            )
            if result is not None:
                return result
            return await asyncio.get_running_loop().run_in_executor(
                None, request_json, method, url_path, payload
            )

        try:
            if action == "audio.route.toggle_mute":
                status, current = await request_node("GET", path)
                document = current.get("document") if isinstance(current, dict) else None
                routes = document.get("routes") if isinstance(document, dict) else None
                if current.get("_oversized") is True:
                    return {"ok": False, "status_code": 502, "code": "audio-route-document-too-large", "detail": "saved route document exceeds the supported read limit"}
                matches = [route for route in routes if isinstance(route, dict) and route.get("id") == selector] if isinstance(routes, list) else []
                if status != 200 or current.get("ok") is not True or len(matches) != 1 or not isinstance(matches[0].get("muted"), bool):
                    return {"ok": False, "status_code": status if 400 <= status <= 599 else 409, "code": str(current.get("code") or "audio-route-stale"), "detail": "saved route is missing, ambiguous, or unreadable"}
                body = {"muted": not matches[0]["muted"]}
            status, result = await request_node("POST", route_path, body)
        except Exception as error:
            log.warning("%s → %s request failed (%s)", action, node.id, type(error).__name__)
            return {"ok": False, "status_code": 502, "code": "audio-route-control-request-failed", "detail": "saved route control request failed"}
        if 200 <= status < 300 and result.get("ok") is True:
            return {
                "ok": True,
                "supported": True,
                "experimental": True,
                "saved_only": action in {"audio.route.enable", "audio.route.disable", "audio.route.output", "audio.route.channel_map"},
                "applies_routes": False,
                "result": result,
            }
        return {"ok": False, "status_code": status if 400 <= status <= 599 else 502,
                "supported": status != 501, "code": str(result.get("code") or "audio-route-control-failed")[:96],
                "detail": str(result.get("detail") or result.get("error") or "saved route control was not accepted")[:512]}

    async def _proxy_saved_mix_bus_control(
        self, target: str, selector: str | None, action: str, value: Any
    ) -> dict[str, Any]:
        """Persist a mix-bus master control; the saved graph remains unapplied."""
        import urllib.error
        import urllib.parse
        import urllib.request

        try:
            selector_bytes = len(selector.encode("utf-8")) if isinstance(selector, str) else 0
        except UnicodeEncodeError:
            selector_bytes = 129
        if (not isinstance(selector, str) or not selector.strip() or selector_bytes > 128
                or any(unicodedata.category(char) == "Cc" for char in selector)):
            return {"ok": False, "status_code": 422, "code": "audio-mix-bus-selector-invalid", "detail": "mix-bus actions require an explicit stable bus ID selector"}
        if action == "audio.mix_bus.master_gain":
            try:
                gain_millidb = _normalized_route_gain_millidb(value)
            except ValueError:
                return {"ok": False, "status_code": 422, "code": "audio-mix-bus-gain-invalid", "detail": "mix-bus master gain requires a normalized value in 0..1"}
            body = {"master_gain_millidb": gain_millidb}
        elif action == "audio.mix_bus.mute":
            if not isinstance(value, bool):
                return {"ok": False, "status_code": 422, "code": "audio-mix-bus-mute-invalid", "detail": "mix-bus mute requires an explicit boolean"}
            body = {"master_muted": value}
        else:
            return {"ok": False, "status_code": 422, "code": "audio-mix-bus-action-invalid", "detail": "unsupported mix-bus control"}

        node = self._state.get_active_node() if target == "@active" else next(
            (candidate for candidate in self._state.nodes.values()
             if candidate.id == target or candidate.id.split(".", 1)[0] == target),
            None,
        )
        if not node or not node.api_port:
            return {"ok": False, "status_code": 503, "code": "audio-node-unavailable", "detail": "mix-bus target node is unavailable"}
        host = f"[{node.host}]" if ":" in node.host and not node.host.startswith("[") else node.host
        base_url = f"http://{host}:{node.api_port}"
        headers = node_api_headers_for_state(node, self._state)
        bus_path = f"/audio/routing-intent/mix-buses/{urllib.parse.quote(selector, safe='')}/controls"

        def request_json():
            request_headers = dict(headers)
            request_headers["Content-Type"] = "application/json"
            request = urllib.request.Request(
                base_url + bus_path,
                data=json.dumps(body).encode("utf-8"),
                headers=request_headers,
                method="POST",
            )
            try:
                response = urllib.request.urlopen(request, timeout=10)
            except urllib.error.HTTPError as error:
                response = error
            with response:
                raw = response.read(64 * 1024)
                try:
                    decoded = json.loads(raw) if raw else {}
                except (json.JSONDecodeError, UnicodeDecodeError):
                    decoded = {}
                return response.code, decoded if isinstance(decoded, dict) else {}

        try:
            loop = asyncio.get_running_loop()
            core_result = await self._core_node_json(node, "POST", bus_path, body)
            if core_result is None:
                status, result = await loop.run_in_executor(None, request_json)
            else:
                status, result = core_result
        except Exception as error:
            log.warning("%s → %s request failed (%s)", action, node.id, type(error).__name__)
            return {"ok": False, "status_code": 502, "code": "audio-mix-bus-control-request-failed", "detail": "mix-bus control request failed"}
        if 200 <= status < 300 and result.get("ok") is True:
            return {"ok": True, "supported": True, "saved_only": True, "applies_routes": False, "result": result}
        return {"ok": False, "status_code": status if 400 <= status <= 599 else 502,
                "supported": status != 501, "code": str(result.get("code") or "audio-mix-bus-control-failed")[:96],
                "detail": str(result.get("detail") or result.get("error") or "mix-bus control was not accepted")[:512]}

    async def _proxy_audio_object_control(
        self,
        target: str,
        selector: str | None,
        action: str,
        value: Any,
    ) -> dict[str, Any]:
        """Set a current endpoint/session control through the node audio API."""
        import urllib.error
        import urllib.parse
        import urllib.request

        is_endpoint = action.startswith("audio.endpoint.")
        object_kind = "endpoint" if is_endpoint else "stream"
        object_id = "endpoint_id" if is_endpoint else "stream_id"
        max_selector_length = 2048 if is_endpoint else 8192
        try:
            selector_bytes = len(selector.encode("utf-8")) if isinstance(selector, str) else 0
        except UnicodeEncodeError:
            selector_bytes = max_selector_length + 1
        if (
            not isinstance(selector, str)
            or not selector.strip()
            or selector_bytes > max_selector_length
            or any(unicodedata.category(char) == "Cc" for char in selector)
        ):
            log.warning("%s requires a valid %s selector", action, object_kind)
            return {"ok": False, "status_code": 422, "code": "audio-selector-invalid", "detail": f"{action} requires a valid {object_kind} selector"}

        request_body: dict[str, Any] = {object_id: selector}
        if action.endswith(".volume"):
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
                log.warning("%s requires a finite normalized volume in 0..1", action)
                return {"ok": False, "status_code": 422, "code": "audio-volume-invalid", "detail": f"{action} requires a normalized volume in 0..1"}
            request_body["volume"] = normalized_value
        elif action.endswith(".mute"):
            if not isinstance(value, bool):
                log.warning("%s requires an explicit boolean mute value", action)
                return {"ok": False, "status_code": 422, "code": "audio-mute-invalid", "detail": f"{action} requires an explicit boolean mute value"}
            request_body["muted"] = value

        if target == "@active":
            node = self._state.get_active_node()
        else:
            node = next(
                (
                    candidate
                    for candidate in self._state.nodes.values()
                    if candidate.id == target
                    or candidate.id.split(".", 1)[0] == target
                    or candidate.audio_sink == target
                ),
                None,
            )
        if not node or not node.api_port:
            log.warning("%s target node %r is unavailable or has no API port", action, target)
            return {"ok": False, "status_code": 503, "code": "audio-node-unavailable", "detail": f"{action} target node is unavailable or has no API port"}

        host = node.host
        if ":" in host and not host.startswith("["):
            host = f"[{host}]"
        base_url = f"http://{host}:{node.api_port}"
        headers = node_api_headers_for_state(node, self._state)
        path = f"/audio/{'endpoints' if is_endpoint else 'streams'}/controls"
        query = urllib.parse.urlencode({object_id: selector})

        def request_json(method: str, body: bytes | None = None) -> tuple[int, dict[str, Any]]:
            request_headers = dict(headers)
            if body is not None:
                request_headers["Content-Type"] = "application/json"
            request = urllib.request.Request(
                f"{base_url}{path}?{query}" if method == "GET" else f"{base_url}{path}",
                data=body,
                headers=request_headers,
                method=method,
            )
            try:
                response = urllib.request.urlopen(request, timeout=10)
            except urllib.error.HTTPError as error:
                response = error
            with response:
                payload = response.read(64 * 1024)
                try:
                    decoded = json.loads(payload) if payload else {}
                except (json.JSONDecodeError, UnicodeDecodeError):
                    decoded = {}
                return response.code, decoded if isinstance(decoded, dict) else {}

        async def request_node(method: str, body: bytes | None = None):
            request_path = f"{path}?{query}" if method == "GET" else path
            payload = json.loads(body) if body is not None else None
            core_result = await self._core_node_json(node, method, request_path, payload)
            if core_result is not None:
                return core_result
            return await asyncio.get_running_loop().run_in_executor(
                None, request_json, method, body
            )

        try:
            if action.endswith(".toggle_mute"):
                status, current = await request_node("GET")
                if status != 200 or current.get("ok") is not True or not isinstance(current.get("muted"), bool):
                    log.warning("%s → %s mute state unavailable (HTTP %d)", action, node.id, status)
                    return {
                        "ok": False,
                        "status_code": 501 if status == 501 else (status if 400 <= status <= 599 else 502),
                        "supported": status != 501,
                        "code": str(current.get("code") or "audio-mute-state-unavailable")[:96],
                        "detail": str(current.get("error") or f"{action} mute state unavailable for the selected object"),
                    }
                request_body["muted"] = not current["muted"]
            status, result = await request_node("POST", json.dumps(request_body).encode("utf-8"))
        except Exception as error:
            log.warning("%s → %s request failed (%s)", action, node.id, type(error).__name__)
            return {"ok": False, "status_code": 502, "code": "audio-control-request-failed", "detail": f"{action} request failed"}

        if status == 501 or result.get("code") in {
            "audio-endpoint-controls-unsupported",
            "audio-stream-controls-unsupported",
        }:
            log.info("%s → %s unsupported by the audio backend", action, node.id)
        elif (
            200 <= status < 300
            and result.get("ok") is True
            and result.get("accepted", True) is not False
        ):
            log.info("%s accepted by %s", action, node.id)
        else:
            code = str(result.get("code") or "unknown")[:96]
            log.warning("%s → %s failed (HTTP %d, %s)", action, node.id, status, code)
        if (
            200 <= status < 300
            and result.get("ok") is True
            and result.get("accepted", True) is not False
        ):
            return {
                "ok": True,
                "supported": True,
                "accepted": result.get("accepted", True),
                "result": result,
            }
        return {
            "ok": False,
            "status_code": 501 if status == 501 else (status if 400 <= status <= 599 else 502),
            "supported": status != 501,
            "code": str(result.get("code") or "audio-control-rejected")[:96],
            "detail": str(result.get("error") or result.get("message") or f"{action} was not accepted"),
        }

    async def _cycle_scenario(self, delta: int) -> None:
        """Cycle through scenarios by delta (+1 = next, -1 = prev)."""
        ids = list(self._scenarios._scenarios.keys())
        if not ids:
            return
        current = self._scenarios.active_id
        if current in ids:
            idx = (ids.index(current) + delta) % len(ids)
        else:
            idx = 0
        next_id = ids[idx]
        try:
            await self._scenarios.activate(next_id)
        except KeyError:
            pass

        # Update all displays bound to @active.*
        await self._update_active_displays()

    async def _proxy_power(self, node_name: str, action: str) -> None:
        """Proxy a power action to a node via its HTTP API."""
        import urllib.request
        # Find node by audio sink name or node ID
        node = None
        for n in self._state.nodes.values():
            if n.audio_sink == node_name or n.id == node_name or n.id.split(".")[0] == node_name:
                node = n
                break
        if not node or not node.api_port:
            log.debug("power.%s: node %r not found or no API port", action, node_name)
            return
        core_request = getattr(self._state, "core_node_http", None)
        if core_request is not None:
            try:
                response = await core_request(
                    node.id,
                    "POST",
                    f"/power/{action}",
                    headers={"Content-Type": "application/json"},
                    body=b"{}",
                    timeout=10.0,
                )
                if 200 <= response.status_code < 300:
                    log.info("Power %s → %s", action, node.id)
                else:
                    log.warning("Power %s → %s failed with HTTP %d", action, node.id, response.status_code)
            except Exception as e:
                log.warning("Power %s → %s failed: %s", action, node.id, e)
            return

        url = f"http://{node.host}:{node.api_port}/power/{action}"
        headers = {"Content-Type": "application/json",
                   **node_api_headers_for_state(node, self._state)}
        try:
            loop = asyncio.get_running_loop()
            req = urllib.request.Request(url, data=b"{}", headers=headers, method="POST")
            await loop.run_in_executor(None, lambda: urllib.request.urlopen(req, timeout=10))
            log.info("Power %s → %s", action, node.id)
        except Exception as e:
            log.warning("Power %s → %s failed: %s", action, node.id, e)

    async def _proxy_media_command(self, target: str, session_id: str, action: str) -> dict[str, Any]:
        """Send a GSMTC transport action to a registered node.

        A ``app:<application_id>`` selector is resolved against a fresh session
        inventory; literal session IDs remain supported for direct bindings.
        """
        import urllib.error
        import urllib.request

        if target == "@active":
            node = self._state.get_active_node()
        else:
            node = next(
                (
                    candidate
                    for candidate in self._state.nodes.values()
                    if candidate.id == target
                    or candidate.id.split(".", 1)[0] == target
                    or candidate.audio_sink == target
                ),
                None,
            )
        if not node or not node.api_port:
            log.warning("media.%s: target node %r is unavailable or has no API port", action, target)
            return {"ok": False, "status_code": 503, "code": "audio-media-node-unavailable", "detail": "media target node is unavailable"}

        host = node.host
        if ":" in host and not host.startswith("["):
            host = f"[{host}]"
        base_url = f"http://{host}:{node.api_port}"
        headers = node_api_headers_for_state(node, self._state)

        def request_json(path: str, method: str, body: bytes | None = None) -> tuple[int, dict[str, Any]]:
            request_headers = dict(headers)
            if body is not None:
                request_headers["Content-Type"] = "application/json"
            request = urllib.request.Request(
                f"{base_url}{path}", data=body, headers=request_headers, method=method
            )
            try:
                response = urllib.request.urlopen(request, timeout=10)
            except urllib.error.HTTPError as error:
                response = error
            with response:
                payload = response.read(64 * 1024)
                try:
                    decoded = json.loads(payload) if payload else {}
                except (json.JSONDecodeError, UnicodeDecodeError):
                    decoded = {}
                return response.code, decoded if isinstance(decoded, dict) else {}

        async def request_node(path: str, method: str, body: bytes | None = None):
            payload = json.loads(body) if body is not None else None
            core_result = await self._core_node_json(node, method, path, payload)
            if core_result is not None:
                return core_result
            return await asyncio.get_running_loop().run_in_executor(
                None, request_json, path, method, body
            )

        if session_id.startswith("app:"):
            application_id = session_id[len("app:"):]
            if (
                not application_id
                or len(application_id) > 1024
                or any(unicodedata.category(c) == "Cc" for c in application_id)
            ):
                log.warning("media.%s: app selector has an invalid application_id", action)
                return {"ok": False, "status_code": 422, "code": "audio-media-selector-invalid", "detail": "media app selector is invalid"}
            try:
                inventory_status, inventory = await request_node(
                    "/audio/media/sessions", "GET"
                )
            except Exception as error:
                log.warning(
                    "media.%s → %s session lookup failed (%s)",
                    action,
                    node.id,
                    type(error).__name__,
                )
                return {"ok": False, "status_code": 502, "code": "audio-media-session-lookup-failed", "detail": "media session lookup failed"}
            if inventory_status != 200 or inventory.get("ok") is not True:
                code = str(inventory.get("code") or "unknown")[:96]
                log.warning(
                    "media.%s → %s session lookup unavailable (HTTP %d, %s)",
                    action,
                    node.id,
                    inventory_status,
                    code,
                )
                return {"ok": False, "status_code": inventory_status if 400 <= inventory_status <= 599 else 502, "code": "audio-media-session-inventory-unavailable", "detail": "media session inventory is unavailable"}
            sessions = inventory.get("sessions")
            if not isinstance(sessions, list):
                log.warning("media.%s → %s returned an invalid session inventory", action, node.id)
                return {"ok": False, "status_code": 502, "code": "audio-media-session-inventory-invalid", "detail": "media session inventory is invalid"}
            matches = [
                session
                for session in sessions
                if isinstance(session, dict)
                and session.get("application_id") == application_id
                and isinstance(session.get("id"), str)
                and session["id"]
            ]
            if not matches:
                log.info("media.%s → %s has no current session for the selected app", action, node.id)
                return {"ok": False, "status_code": 404, "code": "audio-media-session-not-found", "detail": "no current media session matches the selected app"}
            # Prefer the current session; when multiple candidates have the
            # same current status, pick the lexically first ephemeral ID.
            selected = min(
                matches,
                key=lambda session: (not bool(session.get("is_current")), session["id"]),
            )
            session_id = selected["id"]
        elif (
            not session_id
            or len(session_id) > 1024
            or any(unicodedata.category(c) == "Cc" for c in session_id)
        ):
            log.warning("media.%s: binding value must be a current session ID or app:<application_id>", action)
            return {"ok": False, "status_code": 422, "code": "audio-media-selector-invalid", "detail": "media session selector is invalid"}

        body = json.dumps({"session_id": session_id, "action": action}).encode("utf-8")
        try:
            status, result = await request_node("/audio/media/command", "POST", body)
        except Exception as error:
            log.warning(
                "media.%s → %s request failed (%s)", action, node.id, type(error).__name__
            )
            return {"ok": False, "status_code": 502, "code": "audio-media-command-request-failed", "detail": "media command request failed"}

        if status == 501 or result.get("code") == "audio-media-command-unsupported":
            log.info("media.%s → %s unsupported by the target session", action, node.id)
            return {"ok": False, "status_code": 501, "code": "audio-media-command-unsupported", "detail": "the media session does not support this command"}
        elif status == 502 or result.get("code") == "audio-media-command-rejected":
            log.warning("media.%s → %s was rejected by the target session", action, node.id)
            return {"ok": False, "status_code": 502, "code": "audio-media-command-rejected", "detail": "the media session rejected this command"}
        elif 200 <= status < 300 and result.get("ok") is True:
            log.info("media.%s accepted by %s", action, node.id)
            return {"ok": True, "supported": True, "result": result}
        else:
            code = str(result.get("code") or "unknown")[:96]
            log.warning("media.%s → %s failed (HTTP %d, %s)", action, node.id, status, code)
            return {"ok": False, "status_code": status if 400 <= status <= 599 else 502, "code": code, "detail": "media command was not accepted"}

    async def _proxy_media_seek(
        self,
        target: str,
        session_selector: str | None,
        value: Any,
    ) -> dict[str, Any]:
        """Map a normalized continuous value to a live GSMTC session range."""
        import urllib.error
        import urllib.request

        if not isinstance(value, (int, float)) or isinstance(value, bool):
            log.warning("media.seek requires a numeric normalized control value")
            return {"ok": False, "outcome": "lookup_failure", "status_code": 422, "code": "audio-media-seek-value-invalid", "detail": "seek value must be a normalized number"}
        normalized = float(value)
        if not math.isfinite(normalized) or not 0.0 <= normalized <= 1.0:
            log.warning("media.seek control value must be finite and within 0..1")
            return {"ok": False, "outcome": "lookup_failure", "status_code": 422, "code": "audio-media-seek-value-invalid", "detail": "seek value must be between 0 and 1"}
        if not isinstance(session_selector, str) or not session_selector:
            log.warning("media.seek requires a session selector in the binding's session field")
            return {"ok": False, "outcome": "lookup_failure", "status_code": 422, "code": "audio-media-selector-invalid", "detail": "a media session selector is required"}
        if (
            len(session_selector) > 1024
            or any(unicodedata.category(c) == "Cc" for c in session_selector)
        ):
            log.warning("media.seek session selector is invalid")
            return {"ok": False, "outcome": "lookup_failure", "status_code": 422, "code": "audio-media-selector-invalid", "detail": "media session selector is invalid"}

        if target == "@active":
            node = self._state.get_active_node()
        else:
            node = next(
                (
                    candidate
                    for candidate in self._state.nodes.values()
                    if candidate.id == target
                    or candidate.id.split(".", 1)[0] == target
                    or candidate.audio_sink == target
                ),
                None,
            )
        if not node or not node.api_port:
            log.warning("media.seek target node %r is unavailable or has no API port", target)
            return {"ok": False, "outcome": "lookup_failure", "status_code": 503, "code": "audio-media-node-unavailable", "detail": "media target node is unavailable"}

        host = node.host
        if ":" in host and not host.startswith("["):
            host = f"[{host}]"
        base_url = f"http://{host}:{node.api_port}"
        headers = node_api_headers_for_state(node, self._state)

        def request_json(path: str, method: str, body: bytes | None = None) -> tuple[int, dict[str, Any]]:
            request_headers = dict(headers)
            if body is not None:
                request_headers["Content-Type"] = "application/json"
            request = urllib.request.Request(
                f"{base_url}{path}", data=body, headers=request_headers, method=method
            )
            try:
                response = urllib.request.urlopen(request, timeout=10)
            except urllib.error.HTTPError as error:
                response = error
            with response:
                payload = response.read(64 * 1024)
                try:
                    decoded = json.loads(payload) if payload else {}
                except (json.JSONDecodeError, UnicodeDecodeError):
                    decoded = {}
                return response.code, decoded if isinstance(decoded, dict) else {}

        async def request_node(path: str, method: str, body: bytes | None = None):
            payload = json.loads(body) if body is not None else None
            core_result = await self._core_node_json(node, method, path, payload)
            if core_result is not None:
                return core_result
            return await asyncio.get_running_loop().run_in_executor(
                None, request_json, path, method, body
            )

        try:
            inventory_status, inventory = await request_node("/audio/media/sessions", "GET")
        except Exception as error:
            log.warning("media.seek → %s session lookup failed (%s)", node.id, type(error).__name__)
            return {"ok": False, "outcome": "lookup_failure", "status_code": 502, "code": "audio-media-session-lookup-failed", "detail": "media session lookup failed"}
        if inventory_status != 200 or inventory.get("ok") is not True:
            code = str(inventory.get("code") or "unknown")[:96]
            log.warning(
                "media.seek → %s session lookup unavailable (HTTP %d, %s)",
                node.id,
                inventory_status,
                code,
            )
            return {"ok": False, "outcome": "lookup_failure", "status_code": inventory_status if 400 <= inventory_status <= 599 else 502, "code": "audio-media-session-inventory-unavailable", "detail": "media session inventory is unavailable"}
        sessions = inventory.get("sessions")
        if not isinstance(sessions, list):
            log.warning("media.seek → %s returned an invalid session inventory", node.id)
            return {"ok": False, "outcome": "lookup_failure", "status_code": 502, "code": "audio-media-session-inventory-invalid", "detail": "media session inventory is invalid"}

        if session_selector.startswith("app:"):
            application_id = session_selector[len("app:"):]
            if (
                not application_id
                or len(application_id) > 1024
                or any(unicodedata.category(c) == "Cc" for c in application_id)
            ):
                log.warning("media.seek app selector is invalid")
                return {"ok": False, "outcome": "lookup_failure", "status_code": 422, "code": "audio-media-selector-invalid", "detail": "media app selector is invalid"}
            matches = [
                candidate
                for candidate in sessions
                if isinstance(candidate, dict)
                and candidate.get("application_id") == application_id
                and isinstance(candidate.get("id"), str)
                and candidate["id"]
            ]
            if not matches:
                log.info("media.seek → %s has no current session for the selected app", node.id)
                return {"ok": False, "outcome": "lookup_failure", "status_code": 404, "code": "audio-media-session-not-found", "detail": "no current media session matches the selected app"}
            selected = min(
                matches,
                key=lambda candidate: (not bool(candidate.get("is_current")), candidate["id"]),
            )
        else:
            selected = next(
                (
                    candidate
                    for candidate in sessions
                    if isinstance(candidate, dict)
                    and candidate.get("id") == session_selector
                ),
                None,
            )
            if selected is None:
                log.info("media.seek → %s has no current session for the selector", node.id)
                return {"ok": False, "outcome": "lookup_failure", "status_code": 404, "code": "audio-media-session-not-found", "detail": "media session selector was not found"}

        capabilities = selected.get("capabilities")
        timeline = selected.get("timeline")
        if not isinstance(capabilities, dict) or capabilities.get("seek") is not True:
            log.info("media.seek → %s is unsupported by the selected session", node.id)
            return {"ok": False, "outcome": "unsupported", "status_code": 501, "code": "audio-media-seek-unsupported", "detail": "the media session does not support seeking"}
        if not isinstance(timeline, dict):
            log.info("media.seek → %s has no seek timeline for the selected session", node.id)
            return {"ok": False, "outcome": "unsupported", "status_code": 501, "code": "audio-media-seek-unsupported", "detail": "the media session has no seek timeline"}
        min_seek_ms = timeline.get("min_seek_ms")
        max_seek_ms = timeline.get("max_seek_ms")
        if (
            not isinstance(min_seek_ms, int)
            or isinstance(min_seek_ms, bool)
            or not isinstance(max_seek_ms, int)
            or isinstance(max_seek_ms, bool)
            or max_seek_ms <= min_seek_ms
        ):
            log.info("media.seek → %s has invalid seek bounds", node.id)
            return {"ok": False, "outcome": "unsupported", "status_code": 501, "code": "audio-media-seek-unsupported", "detail": "the media session has invalid seek bounds"}
        requested_position_ms = int(
            math.floor(min_seek_ms + normalized * (max_seek_ms - min_seek_ms) + 0.5)
        )
        session_id = selected.get("id")
        body = json.dumps({
            "session_id": session_id,
            "requested_position_ms": requested_position_ms,
        }).encode("utf-8")
        try:
            status, result = await request_node("/audio/media/seek", "POST", body)
        except Exception as error:
            log.warning("media.seek → %s request failed (%s)", node.id, type(error).__name__)
            return {"ok": False, "outcome": "lookup_failure", "status_code": 502, "code": "audio-media-seek-request-failed", "detail": "media seek request failed"}

        code = str(result.get("code") or "unknown")[:96]
        if status == 501 or code == "audio-media-seek-unsupported":
            log.info("media.seek → %s unsupported (HTTP %d)", node.id, status)
            return {"ok": False, "outcome": "unsupported", "status_code": 501, "code": "audio-media-seek-unsupported", "detail": "the media session does not support seeking"}
        elif status == 502 or code == "audio-media-seek-rejected":
            log.warning("media.seek → %s rejected by the target session (HTTP %d)", node.id, status)
            return {"ok": False, "outcome": "rejected", "status_code": 502, "code": "audio-media-seek-rejected", "detail": "the media session rejected the seek request"}
        elif (
            200 <= status < 300
            and result.get("ok") is True
            and isinstance(result.get("result"), dict)
            and result["result"].get("accepted") is True
        ):
            log.info("media.seek accepted by %s", node.id)
            return {"ok": True, "outcome": "accepted", "supported": True, "result": result}
        else:
            log.warning("media.seek → %s failed (HTTP %d, %s)", node.id, status, code)
            return {"ok": False, "outcome": "lookup_failure", "status_code": status if 400 <= status <= 599 else 502, "code": code, "detail": "media seek was not accepted"}

    def _resolve_target(self, target: str) -> str | None:
        """Resolve @active to the active node's audio source name."""
        if target == "@active":
            active = self._state.get_active_node()
            if active and active.audio_sink:
                return active.audio_sink
            return None
        return target

    # ── Outbound: action state changed → update surfaces ─────────────────────

    async def on_scenario_changed(self, scenario_id: str) -> None:
        """Called when the active scenario changes (from any source)."""
        await self._update_active_displays()

        # Send feedback to controls bound to scenario.activate
        for surface in self._surfaces.values():
            for control in surface.controls.values():
                if not control.binding:
                    continue
                if control.binding.action == "scenario.activate":
                    is_active = (control.binding.target == scenario_id or
                                 control.binding.value == scenario_id)
                    if control.on_feedback:
                        control.on_feedback(is_active)

    async def on_volume_changed(self, node_name: str, volume: float) -> None:
        """Called when a PW node's volume changes (from PipeWireWatcher)."""
        for surface in self._surfaces.values():
            for control in surface.controls.values():
                if not control.binding or control.lockout:
                    continue
                if control.binding.action != "audio.volume":
                    continue
                resolved = self._resolve_target(control.binding.target)
                if resolved == node_name:
                    feedback_val = (control.binding.from_target(volume)
                                    if control.binding.from_target else volume)
                    if control.on_feedback:
                        control.on_feedback(feedback_val)

    async def _update_active_displays(self) -> None:
        """Update all displays bound to @active.* with current scenario info."""
        scenario = self._scenarios.get(self._scenarios.active_id or "")
        for surface in self._surfaces.values():
            for display in surface.displays.values():
                if not display.binding.startswith("@active"):
                    continue
                if not scenario:
                    continue
                text = ""
                color = None
                match display.binding:
                    case "@active.name":
                        text = scenario.name
                        color = scenario.color
                    case "@active.id":
                        text = scenario.id
                    case "@active.color":
                        text = scenario.color
                    case "@active.node":
                        text = (scenario.node_id or "unbound").split(".")[0]
                display.value = text
                if display.on_update:
                    display.on_update(text, color)

    # ── Event trigger rules ──────────────────────────────────────────────────

    def add_trigger_rule(self, rule: EventTriggerRule) -> str:
        """Register a trigger rule. Returns the rule_id."""
        self._trigger_rules.append(rule)
        log.info("Trigger rule added: %s → %s (filters=%s)", rule.event_type, rule.action, rule.filters)
        return rule.rule_id

    def remove_trigger_rule(self, rule_id: str) -> bool:
        before = len(self._trigger_rules)
        self._trigger_rules = [r for r in self._trigger_rules if r.rule_id != rule_id]
        return len(self._trigger_rules) < before

    def list_trigger_rules(self) -> list[dict[str, Any]]:
        return [
            {
                "rule_id": r.rule_id,
                "event_type": r.event_type,
                "filters": r.filters,
                "action": r.action,
                "target": r.target,
                "value": r.value,
            }
            for r in self._trigger_rules
        ]

    async def on_event(self, event_type: str, data: dict) -> None:
        """Called for every event broadcast; fires matching trigger rules."""
        for rule in self._trigger_rules:
            if rule.event_type != event_type:
                continue
            if not all(str(data.get(k, "")) == str(v) for k, v in rule.filters.items()):
                continue
            action_value = rule.value if rule.value is not None else data
            log.debug("Trigger rule %s fired: %s → %s", rule.rule_id, event_type, rule.action)
            async with self._action_lock:
                await self._execute_action(rule.action, rule.target, action_value)

    # ── Surface enumeration for API ──────────────────────────────────────────

    def list_surfaces(self) -> list[dict[str, Any]]:
        return [s.to_dict() for s in self._surfaces.values()]


# ── Rust driver IPC reader ────────────────────────────────────────────────────

class DriverIPCReader:
    """
    Connects to the ozma-drivers Unix-domain socket and feeds incoming
    ``ControlEvent`` JSON messages into a :class:`ControlManager`.

    The Rust daemon emits newline-delimited JSON objects of the form::

        {"surface_id": "midi:0", "control_name": "fader_0", "value": 0.75, "seq": 42}

    This reader deserialises each line and calls
    ``manager.on_control_changed(surface_id, control_name, value)``.

    Usage::

        reader = DriverIPCReader("/tmp/ozma-drivers.sock", manager)
        asyncio.create_task(reader.run())
    """

    RECONNECT_DELAY = 3.0   # seconds between reconnection attempts
    READ_TIMEOUT    = 60.0  # seconds; keepalive / stale-connection detection

    def __init__(self, sock_path: str, manager: ControlManager) -> None:
        self._sock_path = sock_path
        self._manager = manager
        self._running = False

    async def run(self) -> None:
        """Connect (with reconnection) and process events until stopped."""
        self._running = True
        while self._running:
            try:
                await self._connect_and_read()
            except asyncio.CancelledError:
                break
            except Exception as exc:
                log.warning(
                    "DriverIPCReader: connection to %s lost (%s); "
                    "retrying in %.0fs",
                    self._sock_path, exc, self.RECONNECT_DELAY,
                )
                await asyncio.sleep(self.RECONNECT_DELAY)

    async def stop(self) -> None:
        self._running = False

    async def _connect_and_read(self) -> None:
        log.info("DriverIPCReader: connecting to %s", self._sock_path)
        reader, _writer = await asyncio.open_unix_connection(self._sock_path)
        log.info("DriverIPCReader: connected")

        while self._running:
            try:
                line = await asyncio.wait_for(
                    reader.readline(), timeout=self.READ_TIMEOUT
                )
            except asyncio.TimeoutError:
                log.debug("DriverIPCReader: read timeout — checking connection")
                continue

            if not line:
                log.info("DriverIPCReader: server closed connection")
                return

            await self._handle_line(line.decode(errors="replace").strip())

    async def _handle_line(self, line: str) -> None:
        if not line:
            return
        try:
            event: dict[str, Any] = __import__("json").loads(line)
        except ValueError:
            log.debug("DriverIPCReader: invalid JSON: %r", line)
            return

        surface_id   = event.get("surface_id", "")
        control_name = event.get("control_name", "")
        value        = event.get("value")

        if not surface_id or not control_name:
            log.debug("DriverIPCReader: incomplete event: %r", event)
            return

        log.debug(
            "DriverIPCReader: event surface=%s control=%s value=%r",
            surface_id, control_name, value,
        )
        await self._manager.on_control_changed(surface_id, control_name, value)


async def connect_driver_ipc(
    sock_path: str,
    manager: ControlManager,
) -> asyncio.Task:
    """
    Convenience helper: create a :class:`DriverIPCReader` and schedule it as
    a background ``asyncio.Task``.

    Returns the task so the caller can cancel it on shutdown::

        task = await connect_driver_ipc("/tmp/ozma-drivers.sock", manager)
        # … on shutdown:
        task.cancel()
    """
    reader = DriverIPCReader(sock_path, manager)
    task = asyncio.create_task(reader.run(), name="driver-ipc-reader")
    log.info("Driver IPC reader task started (sock=%s)", sock_path)
    return task
