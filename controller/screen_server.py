# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
WebSocket server for native-rendering screen devices.

ESP32, Android apps, and dedicated ozma display endpoints connect here
to receive UI definitions and real-time data updates.

JSON protocol (legacy default):

  Client → Server:
    {"type": "register", "device_id": "esp32-desk", "width": 320, "height": 240,
     "capabilities": ["gauge", "bar", "vu_meter", "label", "sparkline"]}

  Server → Client (once, on connect or layout change):
    {"type": "layout", "layout": { ... ScreenLayout JSON ... }}

  Server → Client (at refresh_hz):
    {"type": "data", "d": {"cpu_temp": 65.2, "ram_pct": 72, "scenario_name": "Gaming"}}

  Server → Client (on scenario switch):
    {"type": "scenario", "id": "gaming", "name": "Gaming", "color": "#E04040"}

  Client → Server (optional capability report):
    {"type": "capabilities", "widgets": ["gauge", "bar", "vu_meter", "label"]}

Protobuf protocol (opt-in):

  Registration is still JSON but includes ``"protocol": "protobuf"`` (or the
  alias ``"wire_format": "protobuf"``)::

    {"type": "register", "device_id": "esp32-desk", "protocol": "protobuf"}

  The server then sends one binary ``[tag][protobuf]`` DisplayDefinition frame
  followed by compact DataUpdate frames (see ``display_protocol``).  Devices
  may send binary ActionInvoke and InteractionEvent frames back on the same
  WebSocket.

The server runs alongside the main FastAPI app on a separate port (7391).
"""

from __future__ import annotations

import asyncio
import hmac
import inspect
import ipaddress
import json
import logging
import os
from typing import Any
from urllib.parse import parse_qs

log = logging.getLogger("ozma.screen_server")

SCREEN_WS_PORT = 7391
SCREEN_DEFAULT_HOST = "127.0.0.1"


def resolve_bind() -> str:
    """Screen WS bind address. Defaults to loopback."""
    return os.environ.get("OZMA_SCREEN_BIND", "").strip() or SCREEN_DEFAULT_HOST


def screen_token() -> str:
    """Optional registration token for screen devices."""
    return os.environ.get("OZMA_SCREEN_TOKEN", "").strip()


def is_loopback(host: str) -> bool:
    if host == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


DEFINITION_TYPE = 'application/vnd.ozma.display-definition+json'
SCENE_TYPE = 'application/vnd.ozma.scene+protobuf'


def select_display_method(offer, requirement):
    """Match a device method, never infer support from a rendering tier."""
    methods = offer.get('methods') if isinstance(offer, dict) else None
    if not isinstance(methods, list) or len(methods) > 32:
        return None
    matches = []
    for method in methods:
        if not isinstance(method, dict) or method.get('location') != 'device':
            continue
        name = method.get('id')
        if not isinstance(name, str) or not 0 < len(name) <= 128:
            continue
        if not all(isinstance(method.get(k, []), list) for k in ('accepts', 'schemas', 'interactions')):
            continue
        if requirement['content_type'] not in method.get('accepts', []):
            continue
        if requirement.get('schema') and requirement['schema'] not in method.get('schemas', []):
            continue
        if all(i in method.get('interactions', []) for i in requirement.get('interactions', [])):
            matches.append(name)
    return min(matches, default=None)


class ScreenWebSocketServer:
    """WebSocket server for native-rendering screen devices."""

    def __init__(
        self,
        screen_manager: Any,
        *,
        action_handler: Any = None,
        interaction_handler: Any = None,
        display_requirement: dict | None = None,
    ) -> None:
        self._screen_mgr = screen_manager
        self._server: Any = None
        self._clients: dict[str, Any] = {}  # device_id → (ws, Screen)
        self._protocols: dict[str, str] = {}  # device_id → "json" | "protobuf"
        self._action_handler = action_handler
        self._interaction_handler = interaction_handler
        if display_requirement is not None and display_requirement.get('content_type') not in (DEFINITION_TYPE, SCENE_TYPE):
            raise ValueError('Unsupported screen representation')
        self._requirement = display_requirement

    async def push_scene(self, device_id: str, message: Any) -> None:
        """Push one admitted snapshot or commit on a scene-only connection."""
        import display_protocol as protocol
        if not self._requirement or self._requirement['content_type'] != SCENE_TYPE:
            raise ValueError('This server is configured for definitions')
        if isinstance(message, protocol.scene_pb2.SceneSnapshot):
            tag = protocol.TAG_SCENE_SNAPSHOT
        elif isinstance(message, protocol.scene_pb2.SceneCommit):
            tag = protocol.TAG_SCENE_COMMIT
        else:
            raise TypeError('Expected a scene snapshot or commit')
        ws, screen = self._clients[device_id]
        if not screen.display_method or not screen.enabled:
            raise ValueError('Scene delivery unavailable')
        await ws.send(protocol.encode_frame(tag, message))

    async def push_scene_png(self, device_id: str, resource_id: int, png: bytes) -> None:
        """ImageResource framing; high byte zero keeps IDs distinct from Display tags."""
        if not self._requirement or self._requirement['content_type'] != SCENE_TYPE:
            raise ValueError('This server is configured for definitions')
        if type(resource_id) is not int or not 0 < resource_id < (1 << 56):
            raise ValueError('Expected a positive 56-bit resource ID')
        if len(png) > 1024 * 1024 - 8 or not png.startswith(b'\x89PNG\r\n\x1a\n'):
            raise ValueError('Invalid or oversized scene image')
        ws, screen = self._clients[device_id]
        if not screen.display_method or not screen.enabled:
            raise ValueError('Scene delivery unavailable')
        await ws.send(resource_id.to_bytes(8, 'big') + png)

    @staticmethod
    def _protocol_for(msg: dict) -> str:
        """Return the requested wire format, defaulting to JSON."""
        requested = msg.get("protocol", msg.get("wire_format", "json"))
        if requested is None:
            return "json"
        name = str(requested).strip().lower().replace("-", "_")
        if name in {"protobuf", "proto", "pb", "binary"}:
            return "protobuf"
        return "json"

    async def start(self) -> None:
        host = resolve_bind()
        token = screen_token()
        if not is_loopback(host) and not token:
            log.error(
                "Screen WebSocket server refusing to bind %s:%d — "
                "OZMA_SCREEN_TOKEN is not set. Set a registration token or "
                "use a loopback bind.",
                host, SCREEN_WS_PORT,
            )
            return
        try:
            import websockets
            self._server = await websockets.serve(
                self._handle_client, host, SCREEN_WS_PORT
            )
            log.info("Screen WebSocket server listening on %s:%d", host, SCREEN_WS_PORT)
        except ImportError:
            # Fallback: use aiohttp or skip
            log.info("websockets library not installed — native screen server using asyncio fallback")
            await self._start_asyncio_server(host)

    async def _start_asyncio_server(self, host: str = SCREEN_DEFAULT_HOST) -> None:
        """Minimal WebSocket server using raw asyncio (no external deps)."""
        self._server = await asyncio.start_server(
            self._handle_raw_connection, host, SCREEN_WS_PORT
        )
        log.info("Screen TCP server on %s:%d (raw protocol)", host, SCREEN_WS_PORT)

    async def stop(self) -> None:
        if self._server:
            self._server.close()

    @staticmethod
    def _token_from_path(path: str) -> str:
        """Extract ?token=... from the WebSocket request path."""
        if not path:
            return ""
        query = path.split("?", 1)[1] if "?" in path else ""
        values = parse_qs(query).get("token", [])
        return values[0] if values else ""

    @staticmethod
    def _token_from_message(message: Any) -> str:
        """Extract a registration token from a JSON frame, if present."""
        try:
            if isinstance(message, (bytes, bytearray, memoryview)):
                message = bytes(message)
                if not message.lstrip().startswith(b"{"):
                    return ""
            payload = json.loads(message)
        except (ValueError, TypeError):
            return ""
        if not isinstance(payload, dict):
            return ""
        return str(payload.get("token", ""))

    @staticmethod
    async def _close(ws: Any, code: int, reason: str) -> None:
        try:
            await ws.close(code=code, reason=reason)
        except Exception:
            pass

    async def _handle_client(self, ws: Any, path: str = "") -> None:
        """Handle a WebSocket client connection."""
        device_id = ""
        receipts = False
        expected_token = screen_token()
        authenticated = not expected_token
        if expected_token:
            supplied = self._token_from_path(path)
            authenticated = bool(supplied) and hmac.compare_digest(
                supplied, expected_token
            )
        try:
            async for message in ws:
                if not authenticated:
                    supplied = self._token_from_message(message)
                    if not supplied or not hmac.compare_digest(supplied, expected_token):
                        log.warning("Screen connection rejected: invalid registration token")
                        await self._close(ws, 4001, "Authentication required")
                        return
                    authenticated = True
                if isinstance(message, (bytes, bytearray, memoryview)):
                    raw = bytes(message)
                    # Some legacy clients send JSON registration frames as
                    # binary WebSocket messages.  Preserve that path; anything
                    # else is a protobuf Display frame.
                    if not raw.lstrip().startswith(b"{"):
                        decoded = await self._handle_binary_message(device_id, raw)
                        if receipts and decoded:
                            import display_protocol as protocol
                            tag, event = decoded
                            if tag == protocol.TAG_INTERACTION_EVENT and event.WhichOneof('event') == 'action':
                                await ws.send(json.dumps({'type': 'receipt', 'result': 'received',
                                                          'key': str(event.action.idempotency_key)}))
                        continue
                    message = raw

                try:
                    msg = json.loads(message)
                except (ValueError, TypeError):
                    log.debug("Ignoring malformed screen message from %s",
                              device_id or "unknown")
                    continue
                if not isinstance(msg, dict):
                    continue
                msg_type = msg.get("type", "")

                if msg_type == "register":
                    receipts = msg.get('action_receipts') is True
                    selection = {}
                    need = self._requirement or {'content_type': DEFINITION_TYPE, 'interactions': []}
                    if 'display' in msg or self._requirement is not None:
                        selected = select_display_method(msg.get('display'), need)
                        if not selected or self._protocol_for(msg) != 'protobuf':
                            await self._close(ws, 1008, 'No compatible display method')
                            return
                        selection = {'method': selected, 'requirement': need}
                    device_id = msg.get("device_id", f"device-{id(ws)}")
                    width = msg.get("width", 320)
                    height = msg.get("height", 240)
                    capabilities = msg.get("capabilities", [])
                    protocol = self._protocol_for(msg)

                    log.info("Native screen connected: %s (%dx%d, caps: %s, wire=%s)",
                             device_id, width, height, capabilities, protocol)

                    # Create the tier-2 driver for the requested wire format.
                    from screen_manager import Screen, NativeRenderDriver

                    if protocol == "protobuf":
                        from screen_drivers import NativeRenderProtobufDriver

                        driver = NativeRenderProtobufDriver(
                            device_id,
                            on_action=self._on_action,
                            on_interaction=self._on_interaction,
                        )
                    else:
                        driver = NativeRenderDriver(device_id)
                    driver.set_websocket(ws)

                    screen = Screen(
                        id=device_id,
                        name=msg.get("name", device_id),
                        width=width,
                        height=height,
                        driver=driver,
                        layout_id=msg.get("layout", "panel-status") if need['content_type'] == DEFINITION_TYPE else '',
                        refresh_hz=msg.get("refresh_hz", 10),
                        display_method=selection.get('method'),
                    )
                    self._screen_mgr.register_screen(screen)
                    self._clients[device_id] = (ws, screen)
                    self._protocols[device_id] = protocol

                    # Push initial layout (a DisplayDefinition frame for
                    # protobuf devices, legacy JSON for everyone else).
                    if screen.layout and not selection:
                        await driver.push_layout(screen.layout.to_dict())

                    # Acknowledge. Registration and the ack stay JSON even for
                    # protobuf clients so a device can negotiate with one parser.
                    await ws.send(json.dumps({
                        "type": "registered",
                        "device_id": device_id,
                        "layout_id": screen.layout_id,
                        "protocol": protocol,
                        "wire_format": protocol,
                        **selection,
                    }))
                    if selection and screen.layout:
                        await driver.push_layout(screen.layout.to_dict())

                elif msg_type == "capabilities":
                    log.debug("Device %s capabilities: %s", device_id, msg.get("widgets", []))

        except Exception as e:
            log.debug("Screen client %s disconnected: %s", device_id or "unknown", e)
        finally:
            if device_id:
                self._screen_mgr.unregister_screen(device_id)
                unregister_driver = getattr(
                    self._screen_mgr, "unregister_native_driver", None
                )
                if unregister_driver is not None:
                    unregister_driver(device_id)
                self._clients.pop(device_id, None)
                self._protocols.pop(device_id, None)
                log.info("Native screen disconnected: %s", device_id)

    async def _handle_binary_message(self, device_id: str, frame: bytes) -> tuple[int, Any] | None:
        """Decode an inbound Display frame from a protobuf client."""
        if not device_id:
            log.debug("Ignoring binary screen frame received before registration")
            return
        client = self._clients.get(device_id)
        if client is None:
            return
        screen = client[1]
        handler = getattr(screen.driver, "handle_inbound_frame", None)
        if handler is None:
            log.debug("Ignoring binary frame from JSON client %s", device_id)
            return
        try:
            return await handler(frame)
        except Exception as exc:
            log.debug("Rejected malformed display frame from %s: %s", device_id, exc)

    async def _on_action(self, device_id: str, invoke: Any) -> None:
        """Dispatch an inbound ActionInvoke to the controller."""
        handler = self._action_handler
        if handler is None:
            handler = getattr(self._screen_mgr, "handle_action_invoke", None)
        if handler is None:
            log.info("Action invoke from %s: action_id=%s",
                     device_id, getattr(invoke, "action_id", "?"))
            return
        result = handler(device_id, invoke)
        if inspect.isawaitable(result):
            await result

    async def _on_interaction(self, device_id: str, event: Any) -> None:
        """Dispatch an inbound InteractionEvent to the controller."""
        handler = self._interaction_handler
        if handler is None:
            handler = getattr(self._screen_mgr, "handle_interaction_event", None)
        if handler is None:
            log.debug("Interaction event from %s: node_id=%s",
                      device_id, getattr(event, "node_id", "?"))
            return
        result = handler(device_id, event)
        if inspect.isawaitable(result):
            await result

    async def _handle_raw_connection(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        """Fallback: simple newline-delimited JSON over TCP."""
        device_id = ""
        try:
            while True:
                line = await reader.readline()
                if not line:
                    break
                msg = json.loads(line)
                if msg.get("type") == "register":
                    device_id = msg.get("device_id", "")
                    log.info("Native screen (TCP): %s", device_id)
                    # Simplified — no bidirectional push in TCP fallback
        except Exception:
            pass
        finally:
            writer.close()

    async def broadcast_scenario(self, scenario: dict) -> None:
        """Push scenario change to all connected native devices."""
        msg = json.dumps({"type": "scenario", **scenario})
        for device_id, (ws, screen) in list(self._clients.items()):
            if self._protocols.get(device_id) == "protobuf":
                # Protobuf devices receive scenario variables through typed
                # DataUpdate frames from the screen manager loop.
                continue
            try:
                await ws.send(msg)
            except Exception:
                pass
