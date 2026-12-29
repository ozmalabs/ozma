# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import asyncio
import json
import logging
import os
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from focus_history import FocusHistory
from node_auth import node_api_headers, node_api_token  # re-exported for callers
from node_tokens import NodeTokenStore

log = logging.getLogger("ozma.state")


# Machine class — what kind of machine is this node plugged into?
# Determines security behaviour for remote access and agent control.
#   workstation — someone may be sitting here. Consent can be required,
#                 agent mutating actions default to "notify".
#   server      — headless / unattended. No consent, agent actions auto,
#                 privacy mode is a no-op (no physical display to blank).
#   kiosk       — has a display but no operator. No consent, no privacy.
MACHINE_CLASSES = ("workstation", "server", "kiosk", "camera")

# Wire protocol version this controller speaks. Nodes advertise the pair via
# mDNS (`proto_major`/`proto_minor`) and direct registration (`protocol`). The
# legacy integer `proto` carries the major for one compatibility window.
PROTOCOL_MAJOR = 1
PROTOCOL_MINOR = 0


def negotiate_protocol(major: int, minor: int) -> tuple[int, int] | None:
    """Return the negotiated ``(major, minor)``, or ``None`` for another major.

    Minor gaps are additive: an older minor is accepted unchanged and a newer
    minor is capped at the version this controller implements. A different
    major cannot be served.
    """
    if major != PROTOCOL_MAJOR:
        return None
    return (PROTOCOL_MAJOR, min(minor, PROTOCOL_MINOR))


@dataclass
class NodeInfo:
    id: str           # mDNS instance name, used as stable identifier
    host: str         # resolved IP address
    port: int         # UDP port (always 7331 per spec)
    role: str         # "compute", "presence", "room-mic", "display", etc.
    hw: str           # hardware type, e.g. "milkv-duos", "rpi-zero2w", "teensy41"
    fw_version: str   # firmware version string
    proto_version: int  # protocol major from TXT record (legacy integer)
    # Negotiated protocol pair. ``None`` for nodes registered before version
    # negotiation; mDNS and direct registration always populate them.
    proto_major: int | None = None
    proto_minor: int | None = None
    capabilities: list[str] = field(default_factory=list)
    machine_class: str = "workstation"  # workstation | server | kiosk
    last_seen: float = field(default_factory=time.monotonic)
    # Multi-display outputs (one entry per display head)
    # Each: {"index": 0, "source_type": "dbus"|"vnc"|"ivshmem"|"agent",
    #        "capture_source_id": "vm1-display-0", "width": 1920, "height": 1080}
    display_outputs: list[dict] = field(default_factory=list)
    # Optional display/stream metadata (published via mDNS TXT)
    # Single-display fields kept for backward compatibility
    vnc_host: str | None = None
    vnc_port: int | None = None
    # Hardware node: serves its own HLS stream
    stream_port: int | None = None    # HTTP port on the node
    stream_path: str | None = None    # path, e.g. /stream/stream.m3u8
    # HTTP API port (health + /usb + HLS if video); same as stream_port when both present
    api_port: int | None = None
    # Node HTTP API bearer token, supplied by the node at registration or
    # hydrated from the controller's persistent node token store. The store
    # takes precedence over a registration token. Never serialized by
    # to_dict()/events/dashboard JSON. Empty means "use the controller-wide
    # OZMA_NODE_API_TOKEN, if configured".
    api_token: str = field(default="", repr=False)
    # Audio routing (V0.3)
    audio_type: str | None = None        # "pipewire" | "vban" | None
    audio_sink: str | None = None        # PW null-sink name (pipewire nodes)
    audio_vban_port: int | None = None   # UDP port node emits VBAN on (vban nodes)
    mic_vban_port: int | None = None     # UDP port node listens for mic VBAN (vban nodes)
    # Virtual capture device (soft nodes with v4l2loopback)
    capture_device: str | None = None    # /dev/videoN path on the controller host
    # Camera node fields (machine_class="camera")
    # camera_streams: list of RTSP/HLS streams this camera node provides.
    # Each entry: {"name": "front_door", "rtsp_inbound": "rtsp://...",
    #              "backchannel": "rtsp://...", "hls": "http://..."}
    camera_streams: list[dict] = field(default_factory=list)
    # Frigate instance running on (or paired with) this camera node.
    frigate_host: str | None = None   # hostname/IP of the Frigate API
    frigate_port: int | None = None   # Frigate API port (default 5000)
    # Ownership — which user owns this node (empty = controller default owner)
    owner_user_id: str = ""
    # Registration source — direct HTTP nodes are not evicted by mDNS requery
    direct_registered: bool = False
    # Seat configuration — pushed to agents via config WebSocket
    seat_count: int = 1
    seat_config: dict = field(default_factory=dict)  # {seats: N, profiles: [...], ...}
    # Seat ownership and sharing
    owner_id: str = ""                                 # user ID who owns this node/seat
    shared_with: list[str] = field(default_factory=list)  # user IDs who have access
    share_permissions: dict[str, str] = field(default_factory=dict)  # user_id -> "use"|"manage"|"admin"
    parent_node_id: str = ""                           # if this is a seat, the machine it belongs to
    # Optional explicit seat identity (e.g. "host-seat-0"). Direct registration
    # may supply it; existing nodes that only use the node-name convention keep
    # working unchanged. Grouping is derived at read time by controller/seats.py.
    seat_id: str = ""
    # Mesh link transports this node supports (`wg`, `quic`). Legacy nodes
    # omit the capability and remain WireGuard-only.
    mesh_transports: list[str] = field(default_factory=lambda: ["wg"])
    # QUIC mesh listener endpoint/pin. Legacy nodes omit both; the fingerprint
    # is the current root of trust until a mesh CA exists.
    mesh_quic_port: int | None = None
    mesh_quic_fingerprint: str | None = None
    # Game streaming (V1.2) — Sunshine/Moonlight
    # Set by agent mDNS TXT record ("sunshine_port") or by SunshineManager on enable.
    sunshine_port: int | None = None   # Sunshine stream base port on this node's host
    # Guest IP for soft nodes — the VM's actual network IP, distinct from the
    # host machine IP that mDNS resolves to.  Used by tests and the fleet UI to
    # identify which VM a soft node belongs to.
    vm_guest_ip: str | None = None
    # PCI devices passed through to this node's VM (GPU passthrough etc.)
    # Format: ["0000:31:00.0", "0000:31:00.1"]
    pci_devices: list[str] = field(default_factory=list)

    @property
    def stream_url(self) -> str | None:
        """Full URL to the node's HLS manifest, if it serves one directly."""
        if self.stream_port and self.stream_path:
            return f"http://{self.host}:{self.stream_port}{self.stream_path}"
        return None

    def to_dict(self) -> dict[str, Any]:
        d: dict[str, Any] = {
            "id": self.id,
            "host": self.host,
            "port": self.port,
            "role": self.role,
            "hw": self.hw,
            "fw_version": self.fw_version,
            "proto_version": self.proto_version,
            "capabilities": self.capabilities,
            "machine_class": self.machine_class,
            "display_outputs": self.display_outputs,
            "last_seen": self.last_seen,
        }
        if self.proto_major is not None and self.proto_minor is not None:
            d["proto_major"] = self.proto_major
            d["proto_minor"] = self.proto_minor
        if self.owner_user_id:
            d["owner_user_id"] = self.owner_user_id
        if self.vnc_host:
            d["vnc_host"] = self.vnc_host
        if self.vnc_port:
            d["vnc_port"] = self.vnc_port
        if self.stream_url:
            d["stream_url"] = self.stream_url
        if self.api_port:
            d["api_port"] = self.api_port
        if self.audio_type:
            d["audio_type"] = self.audio_type
        if self.audio_sink:
            d["audio_sink"] = self.audio_sink
        if self.audio_vban_port:
            d["audio_vban_port"] = self.audio_vban_port
        if self.mic_vban_port:
            d["mic_vban_port"] = self.mic_vban_port
        if self.capture_device:
            d["capture_device"] = self.capture_device
        if self.camera_streams:
            d["camera_streams"] = self.camera_streams
        if self.frigate_host:
            d["frigate_host"] = self.frigate_host
        if self.frigate_port:
            d["frigate_port"] = self.frigate_port
        if self.seat_count != 1 or self.seat_config:
            d["seat_count"] = self.seat_count
            d["seat_config"] = self.seat_config
        if self.owner_id:
            d["owner_id"] = self.owner_id
        if self.shared_with:
            d["shared_with"] = self.shared_with
            d["share_permissions"] = self.share_permissions
        if self.parent_node_id:
            d["parent_node_id"] = self.parent_node_id
        if self.seat_id:
            d["seat_id"] = self.seat_id
        d["mesh_transports"] = self.mesh_transports
        if self.mesh_quic_port:
            d["mesh_quic_port"] = self.mesh_quic_port
        if self.mesh_quic_fingerprint:
            d["mesh_quic_fingerprint"] = self.mesh_quic_fingerprint
        if self.sunshine_port:
            d["sunshine_port"] = self.sunshine_port
        if self.vm_guest_ip:
            d["vm_guest_ip"] = self.vm_guest_ip
            # Expose guest IP as "host" so consumers see the VM's IP, not the
            # host machine IP used internally for HID routing.
            d["host"] = self.vm_guest_ip
        if self.pci_devices:
            d["pci_devices"] = self.pci_devices
        return d


class AppState:
    def __init__(self, node_token_store_path: str | Path | None = None) -> None:
        import time
        self.nodes: dict[str, NodeInfo] = {}
        self.active_node_id: str | None = None
        self.focus_history = FocusHistory()
        # Controller-wide fallback bearer token for node HTTP APIs
        # (OZMA_NODE_API_TOKEN). Per-node tokens from the persistent store or
        # registration win; the store takes precedence over registration.
        self.node_api_token: str = ""
        # Persistent per-node token store, loaded at startup. It lives next to
        # the controller (or at OZMA_NODE_TOKEN_STORE) and is never serialized
        # into node list/detail responses or events.
        self.node_tokens: NodeTokenStore = NodeTokenStore(node_token_store_path)
        self._lock = asyncio.Lock()
        # Start time for uptime calculation
        self._start_time: float = time.monotonic()
        # Per-node metadata persisted across controller restarts.
        # Currently tracks vm_guest_ip for soft nodes so controller restart
        # doesn't lose the VM-IP association until the soft node re-registers.
        self._meta_path = Path("nodes_meta.json")
        self._nodes_meta: dict[str, dict] = self._load_meta()

        # Broadcast queue — api.py drains this for WebSocket clients
        self.events: asyncio.Queue[dict[str, Any]] = asyncio.Queue()

        # User manager — set by main.py after UserManager is created
        self.user_manager: Any | None = None

        # Vaultwarden manager — set by main.py if OZMA_VAULTWARDEN=1
        self.vaultwarden_manager: Any | None = None

        # Network provisioner — set by main.py if OZMA_NETWORK_BACKEND is set
        self.network_provisioner: Any | None = None

        # Experimental, read-only Network IR observation registry.
        from network_ir.integration import ReadOnlyNetworkInventory
        fixture_dir = os.environ.get("OZMA_NETWORK_IR_FIXTURES", "").strip()
        if fixture_dir:
            self.network_inventory = ReadOnlyNetworkInventory.from_fixture_directory(Path(fixture_dir))
        else:
            self.network_inventory = ReadOnlyNetworkInventory()

        # Routing graph (Phase 1: observational)
        from routing import RoutingGraph, GraphBuilder
        self.routing_graph: RoutingGraph = RoutingGraph()
        self._graph_builder: GraphBuilder = GraphBuilder(self.routing_graph)

        # Routing engine (Phase 2–6)
        from routing import Router, MeasurementStore, MonitoringJournal, MetricStore
        from routing import MeasurementEngine, BindingLoop, AppStateResolver
        from routing.binding import BindingRegistry
        from routing.monitoring import TrendAlertManager, StateChangeRecord, StateChangeType
        from routing.pipeline_cache import PipelineCache
        self.routing_engine: Router = Router(self.routing_graph)
        self.measurement_store: MeasurementStore = MeasurementStore()
        self.monitoring_journal: MonitoringJournal = MonitoringJournal()
        self.metric_store: MetricStore = MetricStore()
        self.trend_alert_manager: TrendAlertManager = TrendAlertManager()
        self.pipeline_cache: PipelineCache = PipelineCache(self.routing_engine)
        self.measurement_engine: MeasurementEngine = MeasurementEngine(
            self.routing_graph,
            self.measurement_store,
            self.monitoring_journal,
            metric_store=self.metric_store,
        )
        self.binding_registry: BindingRegistry = BindingRegistry()
        self.binding_loop: BindingLoop = BindingLoop(
            self.binding_registry,
            AppStateResolver(self),
            journal=self.monitoring_journal,
        )
        # Bind these for use in add_node/remove_node without re-importing each call
        self._journal_record = StateChangeRecord
        self._journal_type = StateChangeType

    # ── Persistent node metadata ───────────────────────────────────────────────

    def _load_meta(self) -> dict[str, dict]:
        try:
            return json.loads(self._meta_path.read_text())
        except (FileNotFoundError, json.JSONDecodeError):
            return {}

    def _save_meta(self) -> None:
        try:
            self._meta_path.write_text(json.dumps(self._nodes_meta, indent=2))
        except OSError as e:
            log.debug("Could not save nodes_meta.json: %s", e)

    # ── Node lifecycle ─────────────────────────────────────────────────────────

    async def add_node(self, node: NodeInfo) -> None:
        async with self._lock:
            is_new = node.id not in self.nodes
            if not is_new:
                # Merge: keep richer data from either the existing or incoming node.
                # On busy hosts (many Docker/Podman bridges), mDNS resolves
                # the same service on multiple interfaces. An early resolution
                # may arrive before the node has finished starting (missing
                # optional fields like capture_device). A later resolution
                # arrives with the full data. We keep whichever value is set.
                existing = self.nodes[node.id]
                node.capture_device = node.capture_device or existing.capture_device
                node.vnc_host = node.vnc_host or existing.vnc_host
                node.vnc_port = node.vnc_port or existing.vnc_port
                node.audio_type = node.audio_type or existing.audio_type
                node.audio_sink = node.audio_sink or existing.audio_sink
                node.audio_vban_port = node.audio_vban_port or existing.audio_vban_port
                node.mic_vban_port = node.mic_vban_port or existing.mic_vban_port
                node.stream_port = node.stream_port or existing.stream_port
                node.stream_path = node.stream_path or existing.stream_path
                node.api_port = node.api_port or existing.api_port
                # Keep the node bearer token across re-registrations that omit it.
                node.api_token = node.api_token or existing.api_token
                # Preserve machine_class if the incoming registration doesn't set one
                if node.machine_class == "workstation" and existing.machine_class != "workstation":
                    node.machine_class = existing.machine_class
                node.owner_user_id = node.owner_user_id or existing.owner_user_id
                node.display_outputs = node.display_outputs or existing.display_outputs
                node.camera_streams = node.camera_streams or existing.camera_streams
                node.frigate_host = node.frigate_host or existing.frigate_host
                node.frigate_port = node.frigate_port or existing.frigate_port
                # Preserve seat config from existing node (controller-owned)
                node.seat_count = existing.seat_count
                node.seat_config = existing.seat_config or node.seat_config
                # Preserve ownership/sharing (controller-owned, survives re-registration)
                node.owner_id = existing.owner_id or node.owner_id
                node.shared_with = existing.shared_with or node.shared_with
                node.share_permissions = existing.share_permissions or node.share_permissions
                node.parent_node_id = existing.parent_node_id or node.parent_node_id
                node.seat_id = node.seat_id or existing.seat_id
                node.vm_guest_ip = node.vm_guest_ip or existing.vm_guest_ip
                node.vm_guest_ip = node.vm_guest_ip or self._nodes_meta.get(node.id, {}).get("vm_guest_ip")
                if existing.capabilities and not node.capabilities:
                    node.capabilities = existing.capabilities
                elif node.capabilities and existing.capabilities:
                    # Union of capabilities
                    node.capabilities = list(set(node.capabilities) | set(existing.capabilities))
            # Persistent per-node token wins over the registration token. If
            # the store has no entry, adopt the registration token so it
            # survives controller restarts. Rotation always goes through
            # set_node_token() so a re-registration cannot clobber it.
            stored_token = self.node_tokens.get(node.id)
            if stored_token:
                node.api_token = stored_token
            elif self.node_tokens.is_revoked(node.id):
                # Revocation tombstone: ignore a re-registration token until an
                # operator explicitly rotates or forgets it.
                node.api_token = ""
            elif node.api_token:
                self.node_tokens.set(node.id, node.api_token, source="registration")
            # Restore vm_guest_ip from persisted meta for fresh registrations
            if not node.vm_guest_ip:
                node.vm_guest_ip = self._nodes_meta.get(node.id, {}).get("vm_guest_ip")
            # Persist vm_guest_ip when we learn it
            if node.vm_guest_ip:
                self._nodes_meta.setdefault(node.id, {})["vm_guest_ip"] = node.vm_guest_ip
                self._save_meta()
            self.nodes[node.id] = node
        self._graph_builder.apply_node_added(node, self)
        self._graph_builder.seed_measurements(self.measurement_store)
        self.pipeline_cache.invalidate()
        if is_new:
            await self.events.put({"type": "node.online", "node": node.to_dict()})
            self.monitoring_journal.append(self._journal_record(
                type=self._journal_type.device_online,
                device_id=f"node:{node.id}",
                message=f"Node {node.id} registered ({node.host}:{node.port})",
                source="state.add_node",
                severity="info",
            ))
        else:
            self.monitoring_journal.append(self._journal_record(
                type=self._journal_type.metric_refreshed,
                device_id=f"node:{node.id}",
                message=f"Node {node.id} re-registered",
                source="state.add_node",
                severity="info",
            ))

    # ── Per-node token management ─────────────────────────────────────────────

    def token_metadata(self, node_id: str) -> dict[str, Any]:
        """Return token-free metadata for a node's stored token."""
        return self.node_tokens.metadata(node_id)

    def set_node_token(self, node_id: str, token: str, *, source: str = "rotation") -> bool:
        """Persist and apply a node token. Returns ``True`` when it changed."""
        token = str(token or "").strip()
        if not token:
            return False
        changed = self.node_tokens.set(node_id, token, source=source)
        node = self.nodes.get(node_id)
        if node is not None:
            node.api_token = token
        return changed

    def clear_node_token(self, node_id: str) -> bool:
        """Revoke a node token (persistent) and fall back to the global token."""
        removed = self.node_tokens.clear(node_id)
        node = self.nodes.get(node_id)
        if node is not None:
            node.api_token = ""
        return removed

    def forget_node_token(self, node_id: str) -> bool:
        """Hard-delete a token and its revocation tombstone on node cleanup."""
        removed = self.node_tokens.forget(node_id)
        node = self.nodes.get(node_id)
        if node is not None:
            node.api_token = ""
        return removed

    async def remove_node(self, node_id: str, *, forget_token: bool = False) -> None:
        async with self._lock:
            removed = self.nodes.pop(node_id, None)
            self.focus_history.forget_node(node_id)
            if self.active_node_id == node_id:
                self.active_node_id = None
        if forget_token:
            self.forget_node_token(node_id)
        if removed:
            self._graph_builder.apply_node_removed(node_id)
            self.pipeline_cache.invalidate()
            await self.events.put({"type": "node.offline", "node_id": node_id})
            self.monitoring_journal.append(self._journal_record(
                type=self._journal_type.device_offline,
                device_id=f"node:{node_id}",
                message=f"Node {node_id} went offline",
                source="state.remove_node",
                severity="warning",
            ))

    async def set_active_node(self, node_id: str, *, user_id: str | None = None) -> None:
        async with self._lock:
            if node_id not in self.nodes:
                raise KeyError(f"Unknown node: {node_id}")
            previous = self.active_node_id
            self.active_node_id = node_id
            try:
                # Rebuild graph so link statuses reflect the new active node
                self._graph_builder.rebuild(self)
                self._graph_builder.seed_measurements(self.measurement_store)
                self.pipeline_cache.invalidate()
                await self.events.put({"type": "node.switched", "node_id": node_id})
                self.monitoring_journal.append(self._journal_record(
                    type=self._journal_type.pipeline_activated,
                    device_id=f"node:{node_id}",
                    message=f"Active node switched to {node_id}",
                    source="state.set_active_node",
                    severity="info",
                ))
            except (Exception, asyncio.CancelledError):
                self.focus_history.clear()
                raise
            self.focus_history.record(previous, node_id, user_id=user_id)

    def get_active_node(self) -> NodeInfo | None:
        nid = self.active_node_id
        if nid is None:
            return None
        return self.nodes.get(nid)

    def snapshot(self) -> dict[str, Any]:
        return {
            "nodes": {k: v.to_dict() for k, v in self.nodes.items()},
            "active_node_id": self.active_node_id,
        }
