#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Extract the cross-capability coupling of the Python controller (plan node A2).

Static analysis only: the controller sources are parsed with ``ast`` and never
imported or executed. Output is deterministic (sorted, no timestamps, paths
relative to the repository root).

Passes
------
P1  Module inventory and module -> capability assignment (explicit table below).
P2  Direct imports between controller modules. An import of a module-level
    mutable global or of a function that rebinds a ``global`` (singleton
    accessor) is classified ``shared-state``; other imports are ``import``.
P3  Composition-root wiring in ``main.run()`` and ``api.build_app()``:
    objects passed into constructors and methods, attribute injection
    (``a.x = b``), callbacks (``a.on_event = fn``, ``on_alert=fn``,
    ``set_on_changed(b.method)``) and glue tasks. Injected objects are traced
    into the receiving class to find the methods actually called on them.
P4  Event topics: string topics emitted on queues/emitters per module, and
    topic strings tested by other modules (``==``, ``in``, ``startswith``).
    Consumers of the shared ``AppState.events`` queue are listed.
P5  ``AppState`` attribute coupling: capability objects hung on ``state`` and
    the core surface (``state.nodes``, ``state.add_node`` ...) that every
    capability reads.

Edge direction: ``consumer`` depends on ``producer``. For ``rpc`` the producer
serves the call; for ``event`` the producer publishes and the consumer
subscribes; for ``shared-state``/``import`` the producer owns the state/code.

Usage::

    python3 tools/controller_migration/callback_graph.py            # write outputs
    python3 tools/controller_migration/callback_graph.py --out-dir /tmp/x
    python3 tools/controller_migration/callback_graph.py --check    # exit 1 if stale
"""

from __future__ import annotations

import argparse
import ast
import fnmatch
import json
import re
import sys
from collections import defaultdict
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CONTROLLER = REPO / "controller"
DEFAULT_OUT = REPO / "docs" / "controller-migration"
SCHEMA = "ozma.controller-migration.callback-graph/1"

sys.path.insert(0, str(Path(__file__).resolve().parent))
import capability_map as cm  # noqa: E402  (shared module -> capability table)

CAPABILITIES = list(cm.ALL_OWNERS)

# ── P1: module -> capability ──────────────────────────────────────────────────
# Owners come from the shared table in capability_map.py (MODULE_TABLE, with
# sub-package inheritance and SPLITS). Edges whose consumer or producer is a
# split module are re-attributed to the part that uses or exports the symbol
# (see apply_splits).

# Core modules that aggregate over capabilities by design (they read the
# capability registry in the target architecture). Their edges are reported
# but do not count as core -> capability inversions.
AGGREGATORS = {"api", "main", "mcp_server", "graphql_api", "gql"}

# Composition-root glue functions that are not registered as callbacks (tasks,
# resolvers). Owner = the capability that should own the glue after the split.
# ``deliver`` = True means the body delivers bus events to the called objects.
GLUE_OWNER: dict[tuple[str, str], tuple[str, bool]] = {
    ("controller/main.py", "_refresh_mic_curves"): ("audio", False),
    ("controller/main.py", "_mic_curves_refresh_loop"): ("audio", False),
    ("controller/main.py", "_virtual_capture_monitor"): ("video-streams", False),
    ("controller/main.py", "_session_monitor"): ("core", False),
    ("controller/main.py", "_on_signal"): ("core", False),
    ("controller/api.py", "_event_pump"): ("core", True),
    ("controller/api.py", "_media_workflow_scheduler"): ("media", False),
}

# Topic prefixes whose producer cannot be found outside api.py route code.
TOPIC_PREFIX_CAPABILITY: dict[str, str] = {
    "node": "core", "nodes": "core", "user": "core", "auth": "core", "session": "core",
    "seat": "core", "share": "core", "peer": "core", "token": "core", "component": "core",
    "scenario": "automation", "macro": "input", "service": "network-services",
    "publish": "network-services", "stream": "video-streams", "capture": "video-streams",
    "codec": "video-streams", "display": "screens", "screen": "screens", "widget": "screens",
    "control": "control-surfaces", "controls": "control-surfaces", "audio": "audio",
    "camera": "cameras", "rgb": "home-iot", "mesh": "mesh-connect", "connect": "mesh-connect",
    "wg": "mesh-connect", "alert": "observability", "notification": "observability",
    "metrics": "observability", "media": "media", "voice": "voice", "agent": "rpa-vision",
    "ocr": "rpa-vision", "test": "rpa-vision", "automation": "automation", "job": "automation",
    "workflow": "automation", "trigger": "automation", "schedule": "automation",
    "terminal": "remote-access", "remote_desktop": "remote-access", "kvm": "remote-access",
    "backup": "storage-backup", "zfs": "storage-backup", "grid": "grid", "plugin": "plugins",
    "iot": "home-iot", "doorbell": "cameras", "recording": "broadcast", "obs": "broadcast",
    "discovery": "discovery", "device": "discovery", "update": "msp-it", "ota": "msp-it",
    "clipboard": "input", "keyboard": "input", "hid": "input", "motion": "power-devices",
    "power": "power-devices", "ups": "power-devices", "wol": "power-devices",
    "parental": "security-filtering", "dlp": "security-filtering", "threat": "security-filtering",
    "itsm": "msp-it", "msp": "msp-it", "mdm": "msp-it", "saas": "msp-it", "license": "msp-it",
    "provision": "msp-it", "vault": "identity-services", "idp": "identity-services",
    "network": "network-services", "dns": "network-services", "router": "network-services",
    "failover": "network-services", "speedtest": "network-services",
    "bluetooth": "home-iot", "kdeconnect": "home-iot", "esphome": "home-iot",
    "guest": "core", "push": "core", "replay": "broadcast", "tunnel": "mesh-connect",
}

# ── Plan table ("Contract dependencies between capabilities") ────────────────
PLAN_DEPENDENCIES: dict[str, list[str]] = {
    "nodes-proxy": [], "input": [], "audio": [], "video-streams": [], "discovery": [],
    "mesh-connect": [], "observability": [], "storage-backup": [], "network-services": [],
    "control-surfaces": ["input"],
    "screens": ["observability"],
    "automation": ["input", "control-surfaces", "observability"],
    "remote-access": ["nodes-proxy"], "power-devices": ["nodes-proxy"],
    "rpa-vision": ["video-streams", "input"],
    "media": ["video-streams"],
    "cameras": ["video-streams", "observability"],
    "broadcast": ["video-streams", "audio"],
    "home-iot": ["observability"], "msp-it": ["observability"],
    "security-filtering": ["observability"], "identity-services": ["observability"],
    "grid": ["observability"],
    "voice": ["audio", "media", "home-iot"],
}

# ── Resolutions for cycles and core inversions ───────────────────────────────
# Each resolution lists the hard edges (rpc / shared-state / import) it removes.
# A ``match`` narrows by consumer/producer capability and optionally by
# consumer_module / producer_module (exact module, or prefix ending in "."),
# or a substring of the symbol. ``reassign`` moves modules to another
# capability; the resolved graph recomputes the capabilities of their edges.
# Actions: "core" (the shared piece moves into the core), "event" (the call
# becomes an event the other side subscribes to), "contract" (shared code
# becomes SDK contract types or an SDK crate, not a capability dependency),
# "reassign" (the module belongs to another capability), "split" (a router
# that mixes capabilities is split by route; each part calls nodes-proxy).
RESOLUTION_TABLE: list[dict] = [
    {
        "id": "RES-01", "action": "reassign",
        "summary": "gamepad.py and evdev_surface.py are control-surface drivers",
        "detail": ("Both subclass controls.ControlSurface and are registered with "
                   "ControlManager.register_surface(); they belong to control-surfaces "
                   "(the plan lists gamepad under input). Their set_on_changed callbacks "
                   "become intra-capability."),
        "applied_in_table": True,
        "match": [],
    },
    {
        "id": "RES-02", "action": "event",
        "summary": "HID hotkeys reach control-surfaces as an input event",
        "detail": ("HIDForwarder calls control_manager.on_control_changed() for registered "
                   "hotkeys (ScrollLock/Pause). Replace with input publishing "
                   "org.ozma.controller.input/1/hotkey.pressed; control-surfaces subscribes."),
        "match": [{"consumer": "input", "producer": "control-surfaces", "consumer_module": "hid"}],
    },
    {
        "id": "RES-03", "action": "core",
        "summary": "scenario activation is the focus switch and moves to core",
        "detail": ("ScenarioManager.activate()/active_id set the active node, which the plan "
                   "puts in core (session-focus, node C3). Callers use "
                   "org.ozma.controller.core/1#focus.activate and #focus.active. Scenario "
                   "definitions (list/get/upsert) stay in automation."),
        "match": [{"consumer": "*", "producer": "automation", "producer_module": "scenarios",
                   "symbol": "scenarios.activate"},
                  {"consumer": "*", "producer": "automation", "producer_module": "scenarios",
                   "symbol": "scenarios.active_id"}],
    },
    {
        "id": "RES-04", "action": "event",
        "summary": "scenario side effects subscribe to scenario.activated",
        "detail": ("ScenarioManager pushes each switch into AudioRouter.on_scenario_activated, "
                   "RGBOutputManager/BluetoothManager/MotionManager.on_scenario_switch and runs "
                   "rgb.run_transition. Replace with org.ozma.controller.automation/1/"
                   "scenario.activated (topic already emitted); audio, home-iot and "
                   "power-devices subscribe and run their own effects."),
        "match": [{"consumer": "automation", "producer": "audio", "consumer_module": "scenarios"},
                  {"consumer": "automation", "producer": "home-iot", "consumer_module": "scenarios"},
                  {"consumer": "automation", "producer": "power-devices", "consumer_module": "scenarios"}],
    },
    {
        "id": "RES-05", "action": "reassign",
        "summary": "automation.py (HID/OCR script engine) belongs to rpa-vision",
        "detail": ("AutomationEngine drives HID and waits on OCR (text_capture, display_capture); "
                   "TestBench and provisioning call its run_script. Moving it to rpa-vision "
                   "removes the automation <-> rpa-vision cycle and leaves automation with "
                   "scenarios, scheduler, triggers and workflows."),
        "applied_in_table": True,
        "match": [],
    },
    {
        "id": "RES-06", "action": "contract",
        "summary": "input device kinds become SDK contract types",
        "detail": ("routing/device_projection.py lazily imports hid.input_device_kinds while "
                   "hid uses StreamManager for VNC input. The device-kind enumeration moves to "
                   "the SDK contract types (sdk/spec), so video-streams no longer imports input."),
        "match": [{"consumer": "video-streams", "producer": "input", "producer_module": "hid"}],
    },
    {
        "id": "RES-07", "action": "reassign",
        "summary": "media_watch_runtime.py belongs to voice",
        "detail": ("It only exposes the voice movie-watch store (voice_terminal.VoiceConfig, "
                   "pending_for). Moving it to voice removes media -> voice; voice -> media "
                   "stays as the plan has it."),
        "applied_in_table": True,
        "match": [],
    },
    {
        "id": "RES-08", "action": "split",
        "summary": "hardware_parity_api.py is split by route",
        "detail": ("The router mixes AHK macros (automation), Ambilight/SignalRGB (home-iot), "
                   "fan curves and DDC (power-devices) and display importers (screens) on top "
                   "of node_parity_client. Each route moves to its owning capability "
                   "(capability_map.SPLITS) and calls nodes-proxy for the node leg."),
        "applied_in_table": True,
        "match": [],
    },
    {
        "id": "RES-09", "action": "core",
        "summary": "controller identity keypair and node trust move from pairing.MeshCA to core",
        "detail": ("session.SessionManager, sharing, discovery.announce_controller and the "
                   "session-monitor glue read MeshCA.controller_keypair, controller_cert, "
                   "ca_public_key and is_node_trusted. These are controller identity and node "
                   "trust (plan: core key store, node auth, C2/C4). Pairing UX and enrollment "
                   "stay in mesh-connect and call core."),
        "match": [{"consumer": "core", "producer": "mesh-connect", "producer_module": "pairing"},
                  {"consumer": "*", "producer": "mesh-connect", "producer_module": "pairing",
                   "symbol": "controller_keypair"}],
    },
    {
        "id": "RES-10", "action": "core",
        "summary": "resource ownership is registered with core, not resolved by calling back",
        "detail": ("SharingManager's ownership_resolver calls ServiceProxyManager.get_service. "
                   "Instead network-services registers service ownership with "
                   "org.ozma.controller.core/1#resources.set_owner (and other capabilities do the "
                   "same for their resources)."),
        "match": [{"consumer": "core", "producer": "network-services", "consumer_module": "sharing"}],
    },
    {
        "id": "RES-11", "action": "event",
        "summary": "the routing graph leaves AppState; video-streams owns it",
        "detail": ("AppState constructs RoutingGraph, Router, MeasurementEngine, BindingLoop "
                   "and calls GraphBuilder on add/remove node. The core publishes "
                   "org.ozma.controller.core/1/node.added, node.updated and node.removed; "
                   "video-streams owns the routing graph and subscribes."),
        "match": [{"consumer": "core", "producer": "video-streams", "consumer_module": "state"}],
    },
    {
        "id": "RES-12", "action": "event",
        "summary": "network inventory and provisioner leave AppState",
        "detail": ("state.network_inventory (network_ir) and state.network_provisioner "
                   "(net_integrations) are network-services objects hung on AppState. "
                   "network-services owns them and subscribes to core node events."),
        "match": [{"consumer": "core", "producer": "network-services", "consumer_module": "state"}],
    },
    {
        "id": "RES-13", "action": "core",
        "summary": "AppState.vaultwarden_manager is removed",
        "detail": ("main.py hangs VaultwardenManager on AppState. Readers call "
                   "org.ozma.controller.identity-services/1 through the core instead."),
        "match": [{"consumer": "core", "producer": "identity-services", "consumer_module": "state"}],
    },
    {
        "id": "RES-14", "action": "contract",
        "summary": "domain-separated signing helper moves to the SDK signing crate",
        "detail": ("node_component_distribution imports asset_trust.domain_separated_v2_message. "
                   "The helper belongs with ozma-component signing (plan node A5)."),
        "match": [{"consumer": "*", "producer": "screens", "producer_module": "asset_trust",
                   "consumer_module": "node_component_distribution"}],
    },
    {
        "id": "RES-15", "action": "event",
        "summary": "alerts reach phones through an event",
        "detail": ("AlertManager calls KDEConnectBridge.ping() and reads its device list. "
                   "Replace with org.ozma.controller.observability/1/alert.raised; home-iot "
                   "(kdeconnect) subscribes. This keeps the plan edge home-iot -> observability "
                   "acyclic."),
        "match": [{"consumer": "observability", "producer": "home-iot", "consumer_module": "alerts"}],
    },
]

# Plan edges that the code contradicts. The corrected table drops them.
PLAN_EDGES_DROPPED: dict[tuple[str, str], str] = {
    ("automation", "control-surfaces"): (
        "No code path from automation to control-surfaces. The code has the reverse "
        "(ControlManager and FrontPanel read scenarios), which would close a cycle."),
}

# ── Helpers ──────────────────────────────────────────────────────────────────

TOPIC_RE = re.compile(r"^[a-z][a-z0-9_]*(\.[a-z0-9_*]+)+$")
EMIT_NAMES = {
    "put", "put_nowait", "_emit", "emit", "_fire_event", "fire_event", "on_event",
    "_broadcast", "broadcast", "_publish", "publish", "_publish_event", "publish_event",
    "_send_event", "send_event", "_notify", "notify", "_emit_event", "emit_event",
}
STATE_NAMES = {"state", "_state", "app_state", "_app_state", "state_ref", "_state_ref"}
SAFE_GLOBAL_CALLS = {
    "getLogger", "TypeVar", "Path", "compile", "field", "namedtuple", "NewType", "frozenset",
    "tuple", "ConfigDict", "APIRouter", "object", "Field", "Annotated", "TypeAdapter",
    "Struct", "Template", "getenv", "get", "dataclass", "Enum", "IntEnum", "StrEnum",
    "Literal", "Union", "Optional", "cast", "int", "float", "str", "bool", "bytes",
    "timedelta", "partial", "Decimal", "UUID", "ParamSpec", "Pattern", "escape",
    "with_suffix", "resolve", "expanduser", "joinpath", "Lock", "RLock", "Event",
    "Semaphore", "BoundedSemaphore", "lru_cache", "cache", "fromkeys",
}


def rel(path: Path) -> str:
    return path.relative_to(REPO).as_posix()


def module_name(path: Path) -> str:
    parts = list(path.relative_to(CONTROLLER).with_suffix("").parts)
    if parts[-1] == "__init__":
        parts = parts[:-1]
    return ".".join(parts)


def capability_of(mod: str) -> str | None:
    return cm.capability_of(mod)


def discover_modules() -> dict[str, Path]:
    mods: dict[str, Path] = {}
    for p in sorted(CONTROLLER.rglob("*.py")):
        parts = p.relative_to(CONTROLLER).parts
        if any(x in ("tests", "__pycache__", "node_modules") for x in parts):
            continue
        mods[module_name(p)] = p
    return mods


MODULES = discover_modules()
PACKAGES = sorted({m.rsplit(".", 1)[0] for m in MODULES if "." in m} |
                  {".".join(m.split(".")[:i]) for m in MODULES for i in range(1, m.count(".") + 1)})
_TREES: dict[str, ast.Module] = {}


def tree_of(mod: str) -> ast.Module | None:
    if mod not in MODULES:
        return None
    if mod not in _TREES:
        try:
            _TREES[mod] = ast.parse(MODULES[mod].read_text(encoding="utf-8"), filename=str(MODULES[mod]))
        except SyntaxError:
            _TREES[mod] = ast.Module(body=[], type_ignores=[])
    return _TREES[mod]


def parent_map(tree: ast.AST) -> dict[ast.AST, ast.AST]:
    parents: dict[ast.AST, ast.AST] = {}
    for node in ast.walk(tree):
        for child in ast.iter_child_nodes(node):
            parents[child] = node
    return parents


def is_type_checking(node: ast.AST, parents: dict) -> bool:
    cur = node
    while cur in parents:
        par = parents[cur]
        if isinstance(par, ast.If) and cur in par.body:
            t = par.test
            name = t.id if isinstance(t, ast.Name) else t.attr if isinstance(t, ast.Attribute) else ""
            if name == "TYPE_CHECKING":
                return True
        cur = par
    return False


def in_function(node: ast.AST, parents: dict) -> bool:
    cur = node
    while cur in parents:
        cur = parents[cur]
        if isinstance(cur, (ast.FunctionDef, ast.AsyncFunctionDef)):
            return True
    return False


def known(name: str) -> bool:
    return name in MODULES or name in PACKAGES


def resolve_import(importer: str, node: ast.AST) -> list[tuple[str, list[str], str]]:
    """Return [(target_module, imported_names, local_alias_for_plain_import)]."""
    out: list[tuple[str, list[str], str]] = []
    if isinstance(node, ast.Import):
        for a in node.names:
            name = a.name[len("controller."):] if a.name.startswith("controller.") else a.name
            parts = name.split(".")
            for i in range(len(parts), 0, -1):
                cand = ".".join(parts[:i])
                if known(cand):
                    out.append((cand, [], a.asname or parts[0]))
                    break
        return out
    assert isinstance(node, ast.ImportFrom)
    modname = node.module or ""
    if modname.startswith("controller."):
        modname = modname[len("controller."):]
    elif modname == "controller":
        modname = ""
    if node.level:
        pkg = importer.split(".")[:-1] if importer in MODULES and not (
            MODULES[importer].name == "__init__.py") else importer.split(".")
        if MODULES.get(importer) and MODULES[importer].name == "__init__.py":
            pkg = importer.split(".")
        pkg = pkg[: max(0, len(pkg) - (node.level - 1))]
        base = ".".join([p for p in pkg + ([modname] if modname else []) if p])
    else:
        base = modname
    names = [a.name for a in node.names]
    if base and known(base):
        plain: list[str] = []
        for n in names:
            sub = f"{base}.{n}"
            if sub in MODULES:
                out.append((sub, [], n))
            else:
                plain.append(n)
        if plain:
            out.append((base, plain, ""))
    elif not base:
        for n in names:
            if known(n):
                out.append((n, [], n))
    return out


def mutable_globals(mod: str) -> tuple[set[str], set[str]]:
    """(mutable module-level names, functions that rebind a global)."""
    tree = tree_of(mod)
    mutable: set[str] = set()
    accessors: set[str] = set()
    if tree is None:
        return mutable, accessors
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for sub in ast.walk(node):
                if isinstance(sub, ast.Global):
                    mutable.update(sub.names)
                    accessors.add(node.name)
    for stmt in tree.body:
        targets: list[ast.expr] = []
        value = None
        if isinstance(stmt, ast.Assign):
            targets, value = stmt.targets, stmt.value
        elif isinstance(stmt, ast.AnnAssign) and stmt.value is not None:
            targets, value = [stmt.target], stmt.value
        for t in targets:
            if not isinstance(t, ast.Name):
                continue
            n = t.id
            if re.fullmatch(r"_?[A-Z0-9_]+", n) or n.startswith("__"):
                continue
            if isinstance(value, (ast.Dict, ast.List, ast.Set, ast.DictComp, ast.ListComp, ast.SetComp)):
                mutable.add(n)
            elif isinstance(value, ast.Call):
                f = value.func
                fname = f.id if isinstance(f, ast.Name) else f.attr if isinstance(f, ast.Attribute) else ""
                if fname and fname not in SAFE_GLOBAL_CALLS:
                    mutable.add(n)
    return mutable, accessors


def chain(expr: ast.AST) -> tuple[str | None, list[str]]:
    """Name root and attribute path of ``a.b.c`` / ``a.b.c()``."""
    path: list[str] = []
    cur = expr
    while True:
        if isinstance(cur, ast.Call):
            cur = cur.func
        elif isinstance(cur, ast.Attribute):
            path.append(cur.attr)
            cur = cur.value
        elif isinstance(cur, ast.Subscript):
            cur = cur.value
        else:
            break
    if isinstance(cur, ast.Name):
        return cur.id, list(reversed(path))
    return None, list(reversed(path))


def str_const(node: ast.AST) -> str | None:
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.JoinedStr) and node.values:
        first = node.values[0]
        if isinstance(first, ast.Constant) and isinstance(first.value, str) and first.value.endswith("."):
            return first.value + "*"
    return None


def topic_of_dict(d: ast.Dict) -> str | None:
    for k, v in zip(d.keys, d.values):
        if isinstance(k, ast.Constant) and k.value == "type":
            s = str_const(v)
            if s and TOPIC_RE.match(s):
                return s
    return None


def contract(cap: str) -> str:
    return f"org.ozma.controller.{cap}/1"


def short(mod: str) -> str:
    return mod.split(".")[-1].replace("-", "_")


# ── Edge store ───────────────────────────────────────────────────────────────

EDGES: dict[tuple, dict] = {}


def add_edge(*, producer: str, consumer: str, kind: str, file: str, line: int, proposed: str,
             symbol: str, source: str, producer_module: str = "", consumer_module: str = "",
             detail: str = "", topic: str = "", aggregator: bool = False) -> None:
    if producer == consumer or not producer or not consumer:
        return
    key = (kind, producer, consumer, producer_module, consumer_module, symbol, topic, source)
    loc = f"{file}:{line}"
    if key in EDGES:
        e = EDGES[key]
        e["occurrences"] += 1
        if (file, line) < tuple(e["_loc"]):
            e["_loc"] = (file, line)
            e["source"] = loc
        return
    EDGES[key] = {
        "producer": producer, "consumer": consumer, "kind": kind, "source": loc,
        "proposed": proposed, "symbol": symbol, "topic": topic,
        "producer_module": producer_module, "consumer_module": consumer_module,
        "pass": source, "detail": detail, "aggregator": aggregator,
        "occurrences": 1, "_loc": (file, line),
    }


# ── Class tracing (which methods are used on an injected object) ─────────────

def find_class(mod: str, cls: str) -> ast.ClassDef | None:
    tree = tree_of(mod)
    if tree is None:
        return None
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == cls:
            return node
    return None


def find_function(mod: str, cls: str | None, func: str) -> ast.AST | None:
    if cls:
        c = find_class(mod, cls)
        if c is None:
            return None
        for node in c.body:
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == func:
                return node
        return None
    tree = tree_of(mod)
    if tree is None:
        return None
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == func:
            return node
    return None


def param_names(fn: ast.AST, is_method: bool) -> list[str]:
    a = fn.args  # type: ignore[attr-defined]
    names = [x.arg for x in a.posonlyargs + a.args]
    if is_method and names and names[0] in ("self", "cls"):
        names = names[1:]
    return names


def self_attr_uses(c: ast.ClassDef, attrs: set[str]) -> set[str]:
    used: set[str] = set()
    for node in ast.walk(c):
        if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Attribute):
            inner = node.value
            if isinstance(inner.value, ast.Name) and inner.value.id == "self" and inner.attr in attrs:
                used.add(node.attr)
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
            f = node.func
            if isinstance(f.value, ast.Name) and f.value.id == "self" and f.attr in attrs:
                used.add("__call__")
    return used


def trace_param(mod: str, cls: str | None, func: str, param: str | None, index: int | None) -> list[str]:
    fn = find_function(mod, cls, func)
    if fn is None:
        return []
    if param is None and index is not None:
        names = param_names(fn, cls is not None)
        if index < len(names):
            param = names[index]
    if not param:
        return []
    used: set[str] = set()
    stored: set[str] = set()
    for node in ast.walk(fn):
        if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id == param:
            used.add(node.attr)
        if isinstance(node, ast.Assign):
            names_in_value = {n.id for n in ast.walk(node.value) if isinstance(n, ast.Name)}
            if param in names_in_value:
                for t in node.targets:
                    if isinstance(t, ast.Attribute) and isinstance(t.value, ast.Name) and t.value.id == "self":
                        stored.add(t.attr)
    if cls and stored:
        c = find_class(mod, cls)
        if c is not None:
            used |= self_attr_uses(c, stored)
    return sorted(used)


def trace_attr(mod: str, cls: str | None, attr: str) -> list[str]:
    if not cls:
        return []
    c = find_class(mod, cls)
    if c is None:
        return []
    return sorted(self_attr_uses(c, {attr}))


# ── P2: imports ──────────────────────────────────────────────────────────────

IMPORT_EXCLUDED = {"main", "api"}  # composition root (P3) and route aggregator (A1)
GLOBALS_CACHE: dict[str, tuple[set[str], set[str]]] = {}


def globals_of(mod: str) -> tuple[set[str], set[str]]:
    if mod not in GLOBALS_CACHE:
        GLOBALS_CACHE[mod] = mutable_globals(mod)
    return GLOBALS_CACHE[mod]


def pass_imports() -> list[dict]:
    type_only: list[dict] = []
    for mod in sorted(MODULES):
        if mod in IMPORT_EXCLUDED:
            continue
        ccap = capability_of(mod)
        tree = tree_of(mod)
        if tree is None or ccap is None:
            continue
        parents = parent_map(tree)
        file = rel(MODULES[mod])
        grouped: dict[tuple[str, str], dict] = {}
        for node in ast.walk(tree):
            if not isinstance(node, (ast.Import, ast.ImportFrom)):
                continue
            for target, names, alias in resolve_import(mod, node):
                pcap = capability_of(target)
                if pcap is None or pcap == ccap or target == mod:
                    continue
                if is_type_checking(node, parents):
                    type_only.append({"consumer_module": mod, "producer_module": target,
                                      "source": f"{file}:{node.lineno}"})
                    continue
                mutable, accessors = globals_of(target)
                shared = sorted(set(names) & (mutable | accessors))
                if alias and not names:
                    for sub in ast.walk(tree):
                        if (isinstance(sub, ast.Attribute) and isinstance(sub.value, ast.Name)
                                and sub.value.id == alias and sub.attr in (mutable | accessors)):
                            shared.append(sub.attr)
                    shared = sorted(set(shared))
                syms = names or ["<module>"]
                lazy = in_function(node, parents)
                for kind, symset in (("shared-state", shared),
                                     ("import", sorted(set(syms) - set(shared)))):
                    if not symset:
                        continue
                    g = grouped.setdefault((target, kind), {"syms": set(), "line": node.lineno,
                                                            "lazy": True})
                    g["syms"].update(symset)
                    g["line"] = min(g["line"], node.lineno)
                    g["lazy"] = g["lazy"] and lazy
        for (target, kind), g in sorted(grouped.items()):
            syms = sorted(g["syms"])
            member = syms[0] if len(syms) == 1 else "{" + ",".join(syms) + "}"
            add_edge(producer=capability_of(target), consumer=ccap, kind=kind, file=file,
                     line=g["line"], proposed=f"{contract(capability_of(target))}#{short(target)}.{member}",
                     symbol=",".join(syms), source="P2-import", producer_module=target,
                     consumer_module=mod,
                     detail=("lazy import" if g["lazy"] else "module import")
                     + ("; mutable global / singleton accessor" if kind == "shared-state" else ""),
                     aggregator=mod.split(".")[0] in AGGREGATORS)
    return type_only


# ── P3: composition-root wiring ──────────────────────────────────────────────

class Sub:
    __slots__ = ("cap", "module", "cls", "label")

    def __init__(self, cap: str, module: str, cls: str | None, label: str) -> None:
        self.cap, self.module, self.cls, self.label = cap, module, cls, label


PRODUCED_TOPICS: dict[str, set[tuple[str, str, str]]] = defaultdict(set)  # topic -> {(cap, module, loc)}
BUS_PUBLISHERS: list[dict] = []
UNOWNED_GLUE: list[str] = []
STATE_ATTR_CAP: dict[str, tuple[str, str, str]] = {}  # attr -> (cap, module, loc)
BUILD_APP_PARAMS: dict[str, Sub] = {}


def appstate_methods() -> set[str]:
    cls = find_class("state", "AppState")
    if cls is None:
        return set()
    return {n.name for n in cls.body if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
            and not n.name.startswith("__")}


APPSTATE_METHODS = appstate_methods()


class RootAnalyzer:
    def __init__(self, mod: str, fn: ast.AST, initial: dict[str, Sub]) -> None:
        self.mod = mod
        self.file = rel(MODULES[mod])
        self.fn = fn
        self.vars: dict[str, Sub] = dict(initial)
        self.derived: dict[str, tuple[str, str]] = {}  # name -> (root var, attr path)
        self.nested: dict[str, ast.AST] = {}
        self.analyzed: set[str] = set()
        self.imports: dict[str, tuple[str, str]] = {}
        tree = tree_of(mod)
        assert tree is not None
        for node in ast.walk(tree):
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                for target, names, alias in resolve_import(mod, node):
                    for n in names:
                        asn = n
                        for a in node.names:
                            if a.name == n and a.asname:
                                asn = a.asname
                        self.imports[asn] = (target, n)
                    if alias:
                        self.imports[alias] = (target, "")
        for node in ast.walk(fn):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node is not fn:
                self.nested.setdefault(node.name, node)

    # -- helpers
    def edge(self, **kw) -> None:
        kw.setdefault("file", self.file)
        kw.setdefault("source", "P3-wiring")
        kw.setdefault("aggregator", False)
        add_edge(**kw)

    def ctor(self, value: ast.AST) -> tuple[str, str | None, str] | None:
        """(module, class or None, function) for a constructor/factory call."""
        if isinstance(value, ast.IfExp):
            value = value.body
        if isinstance(value, ast.Await):
            value = value.value
        if not isinstance(value, ast.Call):
            return None
        f = value.func
        if isinstance(f, ast.Name) and f.id in self.imports:
            target, sym = self.imports[f.id]
            if sym and sym[0].isupper():
                return target, sym, "__init__"
            if sym:
                return target, None, sym
        if (isinstance(f, ast.Attribute) and isinstance(f.value, ast.Name)
                and f.value.id in self.imports):
            target, sym = self.imports[f.value.id]
            if sym and sym[0].isupper():
                return target, sym, f.attr
            if not sym:
                c = f.attr
                return (target, c, "__init__") if c[:1].isupper() else (target, None, c)
        return None

    def sub_for(self, name: str) -> Sub | None:
        return self.vars.get(name)

    # -- walk
    def run(self) -> None:
        self.walk(self.fn.body)  # type: ignore[attr-defined]
        for (file, name), (owner, deliver) in sorted(GLUE_OWNER.items()):
            if file == self.file and name in self.nested and name not in self.analyzed:
                self.glue(name, owner, deliver, self.nested[name].lineno)

    def walk(self, body: list[ast.stmt]) -> None:
        for stmt in body:
            if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                continue
            if isinstance(stmt, (ast.Assign, ast.AnnAssign)):
                self.assign(stmt)
            elif isinstance(stmt, ast.Expr):
                self.expr_call(stmt.value, stmt.lineno)
            elif isinstance(stmt, ast.Return) and stmt.value is not None:
                self.expr_call(stmt.value, stmt.lineno)
            for field in ("body", "orelse", "finalbody"):
                inner = getattr(stmt, field, None)
                if isinstance(inner, list) and inner and isinstance(inner[0], ast.stmt):
                    self.walk(inner)
            if isinstance(stmt, ast.Try):
                for h in stmt.handlers:
                    self.walk(h.body)

    def assign(self, stmt: ast.stmt) -> None:
        targets = stmt.targets if isinstance(stmt, ast.Assign) else [stmt.target]  # type: ignore
        value = stmt.value  # type: ignore[attr-defined]
        if value is None:
            return
        line = stmt.lineno
        c = self.ctor(value)
        for t in targets:
            if isinstance(t, ast.Name):
                if c is not None and c[2] == "build_app":
                    call = value.value if isinstance(value, ast.Await) else value
                    self.capture_build_app(call)  # type: ignore[arg-type]
                    continue
                if c is not None:
                    module, cls, func = c
                    cap = capability_of(module)
                    if cap is None:
                        continue
                    sub = Sub(cap, module, cls, t.id)
                    call = value.body if isinstance(value, ast.IfExp) else value
                    if isinstance(call, ast.Await):
                        call = call.value
                    if cls is not None:
                        self.vars[t.id] = sub
                    else:
                        self.vars[t.id] = Sub(cap, module, None, t.id)
                    self.call_args(sub, module, cls, func, call, line)  # type: ignore[arg-type]
                else:
                    v = value
                    while isinstance(v, ast.IfExp):
                        v = v.body
                    root, path = chain(v)
                    if root and root in self.vars and self.vars[root].cap:
                        self.derived[t.id] = (root, ".".join(path))
                    elif root and root in self.derived:
                        self.derived[t.id] = self.derived[root]
                    self.expr_call(value, line)
            elif isinstance(t, ast.Attribute) and isinstance(t.value, ast.Name):
                base = t.value.id
                if base in self.vars:
                    self.attr_inject(self.vars[base], t.attr, value, line)
        if c is None:
            pass

    def expr_call(self, expr: ast.AST, line: int) -> None:
        if isinstance(expr, ast.Await):
            expr = expr.value
        if not isinstance(expr, ast.Call):
            for sub in ast.iter_child_nodes(expr):
                if isinstance(sub, (ast.Call, ast.Await)):
                    self.expr_call(sub, line)
            return
        f = expr.func
        # asyncio.create_task(fn()) -> glue task
        if isinstance(f, ast.Attribute) and f.attr in ("create_task", "ensure_future"):
            for a in expr.args:
                if isinstance(a, ast.Call) and isinstance(a.func, ast.Name) and a.func.id in self.nested:
                    key = (self.file, a.func.id)
                    if key in GLUE_OWNER:
                        owner, deliver = GLUE_OWNER[key]
                        self.glue(a.func.id, owner, deliver, line)
                    else:
                        UNOWNED_GLUE.append(f"{self.file}:{line} {a.func.id}")
                else:
                    self.expr_call(a, line)
            return
        root, path = chain(f)
        if root in self.vars and path:
            sub = self.vars[root]
            method = path[-1]
            if len(path) == 1:
                self.call_args(sub, sub.module, sub.cls, method, expr, line, registrar_method=method)
            else:
                self.call_args(sub, sub.module, None, "", expr, line, registrar_method=".".join(path))
            return
        if isinstance(f, ast.Name) and f.id in self.imports:
            target, sym = self.imports[f.id]
            cap = capability_of(target)
            if sym == "build_app":
                self.capture_build_app(expr)
                return
            if cap and sym:
                sub = Sub(cap, target, None, sym)
                self.call_args(sub, target, None, sym, expr, line, registrar_method=sym)
                return
        for a in list(expr.args) + [k.value for k in expr.keywords]:
            if isinstance(a, (ast.Call, ast.Await)):
                self.expr_call(a, line)

    def capture_build_app(self, call: ast.Call) -> None:
        fn = find_function("api", None, "build_app")
        if fn is None:
            return
        names = param_names(fn, False)
        for i, a in enumerate(call.args):
            if isinstance(a, ast.Name) and a.id in self.vars and i < len(names):
                BUILD_APP_PARAMS[names[i]] = self.vars[a.id]
        for k in call.keywords:
            if k.arg and isinstance(k.value, ast.Name) and k.value.id in self.vars:
                BUILD_APP_PARAMS[k.arg] = self.vars[k.value.id]

    def call_args(self, consumer: Sub, module: str, cls: str | None, func: str, call: ast.Call,
                  line: int, registrar_method: str = "") -> None:
        items: list[tuple[str | None, int | None, ast.AST]] = []
        for i, a in enumerate(call.args):
            items.append((None, i, a))
        for k in call.keywords:
            if k.arg:
                items.append((k.arg, None, k.value))
        for pname, idx, a in items:
            self.arg(consumer, module, cls, func, pname, idx, a, line, registrar_method)

    def arg(self, consumer: Sub, module: str, cls: str | None, func: str, pname: str | None,
            idx: int | None, a: ast.AST, line: int, registrar_method: str) -> None:
        if isinstance(a, ast.IfExp):
            self.arg(consumer, module, cls, func, pname, idx, a.body, line, registrar_method)
            return
        if isinstance(a, ast.Await):
            a = a.value
        label = pname or (f"arg{idx}" if idx is not None else "arg")
        reg = (registrar_method or func or "")
        # state.events -> publisher on the core bus
        if (isinstance(a, ast.Attribute) and a.attr == "events" and isinstance(a.value, ast.Name)
                and a.value.id in self.vars and self.vars[a.value.id].cap == "core"):
            BUS_PUBLISHERS.append({"capability": consumer.cap, "module": consumer.module,
                                   "source": f"{self.file}:{line}", "via": label})
            self.edge(producer=consumer.cap, consumer="core", kind="event", line=line,
                      proposed=f"{contract(consumer.cap)}/*", symbol=f"{label}=state.events",
                      producer_module=consumer.module, consumer_module="state", topic="*",
                      detail="publishes onto the shared AppState.events queue (WS broadcast, gql, controls trigger rules)")
            return
        if isinstance(a, ast.Name):
            n = a.id
            if n in self.nested and n not in self.vars:
                self.register(consumer, label if pname else reg, n, line)
                return
            if n in self.vars:
                self.inject(consumer, module, cls, func, pname, idx, self.vars[n], line)
                return
            if n in self.derived:
                root, path = self.derived[n]
                p = self.vars[root]
                sym = f"{short(p.module)}.{path}" if path else short(p.module)
                self.edge(producer=p.cap, consumer=consumer.cap, kind="rpc", line=line,
                          proposed=f"{contract(p.cap)}#{sym}", symbol=sym,
                          producer_module=p.module, consumer_module=consumer.module,
                          detail=f"value from {root}.{path} passed as {label} to {short(consumer.module)}.{reg or func}",
                          aggregator=consumer.module.split('.')[0] in AGGREGATORS)
            return
        root, path = chain(a)
        if root in self.vars and path:
            p = self.vars[root]
            sym = f"{short(p.module)}.{'.'.join(path)}"
            is_call = isinstance(a, ast.Call)
            if not is_call and (label.startswith("on_") or reg.startswith(("set_on", "add_listener", "subscribe"))
                                or label.endswith(("_callback", "_handler"))):
                topic = f"{short(consumer.module)}.{re.sub(r'^(set_)?on_', '', reg or label)}"
                if label.startswith("on_"):
                    topic = f"{short(consumer.module)}.{label[3:]}"
                self.edge(producer=consumer.cap, consumer=p.cap, kind="event", line=line,
                          proposed=f"{contract(consumer.cap)}/{topic}", symbol=sym, topic=topic,
                          producer_module=consumer.module, consumer_module=p.module,
                          detail=f"bound method {root}.{'.'.join(path)} registered as {label} on {short(consumer.module)}",
                          aggregator=consumer.module.split('.')[0] in AGGREGATORS)
                PRODUCED_TOPICS[topic].add((consumer.cap, consumer.module, f"{self.file}:{line}"))
            else:
                self.edge(producer=p.cap, consumer=consumer.cap,
                          kind="shared-state" if p.cap == "core" and p.module == "state" else "rpc",
                          line=line, proposed=f"{contract(p.cap)}#{sym}", symbol=sym,
                          producer_module=p.module, consumer_module=consumer.module,
                          detail=f"{root}.{'.'.join(path)} {'result' if is_call else 'value'} passed as {label} to {short(consumer.module)}.{reg or func}",
                          aggregator=consumer.module.split('.')[0] in AGGREGATORS)
            if isinstance(a, ast.Call):
                for sub in list(a.args) + [k.value for k in a.keywords]:
                    self.arg(consumer, module, cls, func, pname, idx, sub, line, registrar_method)
            return
        for sub in ast.iter_child_nodes(a):
            if isinstance(sub, (ast.expr,)):
                self.arg(consumer, module, cls, func, pname, idx, sub, line, registrar_method)

    def inject(self, consumer: Sub, module: str, cls: str | None, func: str, pname: str | None,
               idx: int | None, p: Sub, line: int) -> None:
        methods = trace_param(module, cls, func, pname, idx) if func else []
        label = pname or (f"arg{idx}" if idx is not None else "arg")
        agg = consumer.module.split(".")[0] in AGGREGATORS
        if not methods:
            methods = ["<reference>"]
        for m in methods:
            kind = ("shared-state" if p.module == "state" and m not in APPSTATE_METHODS
                    else "rpc")
            sym = f"{'state' if p.module == 'state' else short(p.module)}.{m}"
            self.edge(producer=p.cap, consumer=consumer.cap, kind=kind, line=line,
                      proposed=f"{contract(p.cap)}#{sym}", symbol=sym,
                      producer_module=p.module, consumer_module=consumer.module,
                      detail=f"{p.label} injected as {label} into {short(consumer.module)}.{(cls + '.') if cls else ''}{func}",
                      aggregator=agg)

    def attr_inject(self, target: Sub, attr: str, value: ast.AST, line: int) -> None:
        if target.module == "state" and target.cap == "core":
            c = self.ctor(value)
            cap = None
            mod = ""
            if c is not None:
                mod = c[0]
                cap = capability_of(mod)
            elif isinstance(value, ast.Name) and value.id in self.vars:
                cap, mod = self.vars[value.id].cap, self.vars[value.id].module
            if cap:
                STATE_ATTR_CAP[attr] = (cap, mod, f"{self.file}:{line}")
                self.edge(producer=cap, consumer="core", kind="shared-state", line=line,
                          proposed=f"{contract(cap)}#{short(mod)}", symbol=f"state.{attr}",
                          producer_module=mod, consumer_module="state",
                          detail=f"capability object hung on AppState.{attr}; readers reach it through state")
            return
        if isinstance(value, ast.Name) and value.id in self.nested and value.id not in self.vars:
            self.register(target, attr, value.id, line)
            return
        if isinstance(value, ast.Name) and value.id in self.vars:
            p = self.vars[value.id]
            methods = trace_attr(target.module, target.cls, attr) or ["<reference>"]
            for m in methods:
                sym = f"{short(p.module)}.{m}"
                self.edge(producer=p.cap, consumer=target.cap, kind="rpc", line=line,
                          proposed=f"{contract(p.cap)}#{sym}", symbol=sym,
                          producer_module=p.module, consumer_module=target.module,
                          detail=f"{p.label} assigned to {target.label}.{attr}")
            return
        root, path = chain(value)
        if root in self.vars and path and not isinstance(value, ast.Call):
            p = self.vars[root]
            topic = f"{short(target.module)}.{re.sub(r'^_?on_', '', attr)}"
            self.edge(producer=target.cap, consumer=p.cap, kind="event", line=line,
                      proposed=f"{contract(target.cap)}/{topic}", symbol=f"{short(p.module)}.{'.'.join(path)}",
                      topic=topic, producer_module=target.module, consumer_module=p.module,
                      detail=f"{root}.{'.'.join(path)} assigned as {target.label}.{attr}")

    # -- nested function bodies
    def locals_of(self, fn: ast.AST) -> set[str]:
        names = set(param_names(fn, False))
        for node in ast.walk(fn):
            if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store):
                names.add(node.id)
        return names

    def body_targets(self, name: str, seen: set[str]) -> list[tuple[Sub, str, int, str, str]]:
        """[(sub, path, line, access, topic)] reached from nested function ``name``."""
        if name in seen or name not in self.nested:
            return []
        seen.add(name)
        self.analyzed.add(name)
        fn = self.nested[name]
        local = self.locals_of(fn)
        out: list[tuple[Sub, str, int, str, str]] = []
        for node in ast.walk(fn):
            if isinstance(node, ast.Call):
                if isinstance(node.func, ast.Name) and node.func.id in self.nested:
                    out.extend(self.body_targets(node.func.id, seen))
                    continue
                root, path = chain(node.func)
                if root in self.vars and root not in local and path:
                    topic = ""
                    for a in node.args:
                        if isinstance(a, ast.Dict):
                            topic = topic_of_dict(a) or ""
                        s = str_const(a)
                        if s and TOPIC_RE.match(s):
                            topic = s
                    out.append((self.vars[root], ".".join(path), node.lineno, "call", topic))
            elif isinstance(node, ast.Attribute) and isinstance(node.ctx, ast.Load):
                root, path = chain(node)
                if (root in self.vars and root not in local and self.vars[root].module == "state"
                        and len(path) == 1 and path[0] != "events"):
                    out.append((self.vars[root], path[0], node.lineno, "read", ""))
        return out

    def body_topics(self, name: str) -> list[str]:
        fn = self.nested[name]
        topics: set[str] = set()
        for node in ast.walk(fn):
            if isinstance(node, ast.Compare):
                for x in [node.left] + list(node.comparators):
                    s = str_const(x)
                    if s and TOPIC_RE.match(s):
                        topics.add(s)
            if isinstance(node, ast.Dict):
                t = topic_of_dict(node)
                if t:
                    topics.add(t)
        return sorted(topics)

    def returns_value(self, name: str) -> bool:
        return any(isinstance(n, ast.Return) and n.value is not None
                   and not (isinstance(n.value, ast.Constant) and n.value.value is None)
                   for n in ast.walk(self.nested[name]))

    def register(self, registrar: Sub, regname: str, fn_name: str, line: int) -> None:
        """Callback ``fn_name`` registered on ``registrar`` under ``regname``."""
        targets = self.body_targets(fn_name, set())
        rpc_style = self.returns_value(fn_name)
        topics = self.body_topics(fn_name)
        default_topic = f"{short(registrar.module)}.{re.sub(r'^(set_|start_)?_?on_', '', regname)}"
        if not rpc_style:
            for t in topics or [default_topic]:
                PRODUCED_TOPICS[t].add((registrar.cap, registrar.module, f"{self.file}:{line}"))
        topic_list = topics or [default_topic]
        for sub, path, tline, access, put_topic in targets:
            if sub.module == "state" and path in ("events.put", "events.put_nowait"):
                for tp in ([put_topic] if put_topic else topic_list):
                    PRODUCED_TOPICS[tp].add((registrar.cap, registrar.module, f"{self.file}:{tline}"))
                    self.edge(producer=registrar.cap, consumer="core", kind="event", line=tline,
                              proposed=f"{contract(registrar.cap)}/{tp}", symbol="state.events.put",
                              topic=tp, producer_module=registrar.module, consumer_module="state",
                              detail=f"callback {fn_name} (registered as {regname}) republishes on the core bus")
                continue
            sym = f"{'state' if sub.module == 'state' else short(sub.module)}.{path}"
            if rpc_style:
                self.edge(producer=sub.cap, consumer=registrar.cap,
                          kind="shared-state" if access == "read" and path not in APPSTATE_METHODS
                          else "rpc", line=tline,
                          proposed=f"{contract(sub.cap)}#{sym}", symbol=sym,
                          producer_module=sub.module, consumer_module=registrar.module,
                          detail=f"resolver callback {fn_name} registered as {regname} on {registrar.label}")
            else:
                for tp in topic_list:
                    self.edge(producer=registrar.cap, consumer=sub.cap, kind="event", line=tline,
                              proposed=f"{contract(registrar.cap)}/{tp}", symbol=sym, topic=tp,
                              producer_module=registrar.module, consumer_module=sub.module,
                              detail=f"callback {fn_name} registered as {regname} on {registrar.label}; handler calls {sym}")

    def glue(self, fn_name: str, owner: str, deliver: bool, line: int) -> None:
        for sub, path, tline, access, _topic in self.body_targets(fn_name, set()):
            sym = f"{'state' if sub.module == 'state' else short(sub.module)}.{path}"
            if deliver:
                if sub.module == "state":
                    continue
                self.edge(producer=owner, consumer=sub.cap, kind="event", line=tline,
                          proposed=f"{contract(owner)}/*", symbol=sym, topic="*",
                          producer_module="state", consumer_module=sub.module,
                          detail=f"{fn_name} delivers every bus event to {sym} (wildcard subscription)")
                continue
            self.edge(producer=sub.cap, consumer=owner,
                      kind="shared-state" if (access == "read" or sub.module == "state")
                      and path.split(".")[0] not in APPSTATE_METHODS else "rpc",
                      line=tline, proposed=f"{contract(sub.cap)}#{sym}", symbol=sym,
                      producer_module=sub.module, consumer_module=f"{self.mod}.{fn_name}",
                      detail=f"glue task {fn_name} (owner {owner}) calls {sym}")


def pass_wiring() -> None:
    main_tree = tree_of("main")
    run_fn = find_function("main", None, "run")
    if main_tree is not None and run_fn is not None:
        RootAnalyzer("main", run_fn, {}).run()
    build = find_function("api", None, "build_app")
    if build is not None:
        initial = dict(BUILD_APP_PARAMS)
        # Parameters the controller does not pass from main.run fall back to the
        # constructor class named in their annotation.
        api_an = RootAnalyzer("api", build, {})
        for a in build.args.args + build.args.kwonlyargs:  # type: ignore[attr-defined]
            if a.arg in initial or a.annotation is None:
                continue
            names = [n.id for n in ast.walk(a.annotation) if isinstance(n, ast.Name)]
            for n in names:
                if n in api_an.imports and api_an.imports[n][1][:1].isupper():
                    mod = api_an.imports[n][0]
                    cap = capability_of(mod)
                    if cap:
                        initial[a.arg] = Sub(cap, mod, api_an.imports[n][1], a.arg)
                        break
        api_an.vars.update(initial)
        api_an.run()


# ── P4: event topics ─────────────────────────────────────────────────────────

CONSUMED: list[tuple[str, str, str, int]] = []  # (module, string, file, line)
DICT_KEYS: list[tuple[str, str, str, int]] = []  # topic-like dict keys (used for bus consumers only)
BUS_CONSUMERS: list[dict] = []


def pass_topics() -> None:
    for mod in sorted(MODULES):
        if mod == "main":
            continue
        cap = capability_of(mod)
        tree = tree_of(mod)
        if tree is None or cap is None:
            continue
        file = rel(MODULES[mod])
        for node in ast.walk(tree):
            if isinstance(node, ast.Call):
                f = node.func
                fname = f.attr if isinstance(f, ast.Attribute) else f.id if isinstance(f, ast.Name) else ""
                if fname in EMIT_NAMES:
                    topic = None
                    if node.args:
                        s = str_const(node.args[0])
                        if s and TOPIC_RE.match(s):
                            topic = s
                    for a in list(node.args) + [k.value for k in node.keywords]:
                        if isinstance(a, ast.Dict):
                            topic = topic or topic_of_dict(a)
                    for k in node.keywords:
                        if k.arg in ("event_type", "topic"):
                            s = str_const(k.value)
                            if s and TOPIC_RE.match(s):
                                topic = s
                    if topic:
                        PRODUCED_TOPICS[topic].add((cap, mod, f"{file}:{node.lineno}"))
                if fname == "startswith" and node.args:
                    s = str_const(node.args[0])
                    if s and re.fullmatch(r"[a-z][a-z0-9_]*\.([a-z0-9_]+\.)*", s):
                        CONSUMED.append((mod, s + "*", file, node.lineno))
                if fname in ("fnmatch", "fnmatchcase") and len(node.args) > 1:
                    s = str_const(node.args[1])
                    if s and TOPIC_RE.match(s):
                        CONSUMED.append((mod, s, file, node.lineno))
                if fname == "get" and isinstance(f, ast.Attribute):
                    base = f.value
                    bname = base.attr if isinstance(base, ast.Attribute) else base.id if isinstance(base, ast.Name) else ""
                    if bname in ("events", "event_queue", "_event_queue"):
                        BUS_CONSUMERS.append({"capability": cap, "module": mod,
                                              "source": f"{file}:{node.lineno}",
                                              "queue": ast.unparse(base)})
            elif isinstance(node, ast.Dict):
                for k in node.keys:
                    ks = str_const(k) if k is not None else None
                    if ks and TOPIC_RE.match(ks):
                        DICT_KEYS.append((mod, ks, file, k.lineno))
            elif isinstance(node, ast.Compare):
                for x in [node.left] + list(node.comparators):
                    vals = x.elts if isinstance(x, (ast.Tuple, ast.List, ast.Set)) else [x]
                    for v in vals:
                        s = str_const(v)
                        if s and TOPIC_RE.match(s):
                            CONSUMED.append((mod, s, file, node.lineno))


def topic_matches(pattern: str, topic: str) -> bool:
    if pattern == topic:
        return True
    if "*" in pattern and fnmatch.fnmatchcase(topic, pattern):
        return True
    if "*" in topic and fnmatch.fnmatchcase(pattern, topic):
        return True
    return False


def attribute_api_topics() -> None:
    """Topics emitted only from api.py route code get a producer by prefix."""
    for topic in sorted(PRODUCED_TOPICS):
        prods = PRODUCED_TOPICS[topic]
        if not any(m == "api" for _, m, _ in prods):
            continue
        non_api = sorted(c for c, m, _ in prods if m != "api")
        if non_api:
            cap = max(sorted(set(non_api)), key=non_api.count)
            PRODUCED_TOPICS[topic] = {(c if m != "api" else cap, m, l) for c, m, l in prods}
            continue
        prefix = topic.split(".")[0]
        cap = None
        others = sorted(c for t, ps in PRODUCED_TOPICS.items() if t.split(".")[0] == prefix
                        for c, m, _ in ps if m != "api")
        if others:
            cap = max(sorted(set(others)), key=others.count)
        elif prefix in TOPIC_PREFIX_CAPABILITY:
            cap = TOPIC_PREFIX_CAPABILITY[prefix]
        elif capability_of(prefix):
            cap = capability_of(prefix)
        locs = sorted(l for _, _, l in prods)
        PRODUCED_TOPICS[topic] = {(cap or "unattributed", "api", l) for l in locs}


def topic_edges() -> None:
    consumers = {b["module"] for b in BUS_CONSUMERS}
    CONSUMED.extend(k for k in DICT_KEYS if k[0] in consumers)
    for mod, pat, file, line in sorted(set(CONSUMED)):
        ccap = capability_of(mod)
        for topic in sorted(PRODUCED_TOPICS):
            if not topic_matches(pat, topic):
                continue
            for pcap, pmod in sorted({(c, m) for c, m, _ in PRODUCED_TOPICS[topic]}):
                if pcap in (ccap, "unattributed") or pmod == mod:
                    continue
                add_edge(producer=pcap, consumer=ccap, kind="event", file=file, line=line,
                         proposed=f"{contract(pcap)}/{topic}", symbol=pat, topic=topic,
                         source="P4-topic", producer_module=pmod, consumer_module=mod,
                         detail=f"{short(mod)} tests for topic {pat!r} emitted by {pmod}",
                         aggregator=mod.split(".")[0] in AGGREGATORS)


# ── P5: AppState attribute coupling ──────────────────────────────────────────

CORE_STATE_ATTRS: set[str] = set()
CORE_STATE_METHODS: set[str] = set()


def pass_state() -> None:
    cls = find_class("state", "AppState")
    if cls is None:
        return
    for node in cls.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and not node.name.startswith("__"):
            CORE_STATE_METHODS.add(node.name)
    init = find_function("state", "AppState", "__init__")
    local_imports: dict[str, str] = {}
    if init is not None:
        for node in ast.walk(init):
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                for target, names, _ in resolve_import("state", node):
                    for n in names:
                        local_imports[n] = target
        for node in ast.walk(init):
            if isinstance(node, (ast.Assign, ast.AnnAssign)):
                targets = node.targets if isinstance(node, ast.Assign) else [node.target]
                for t in targets:
                    if isinstance(t, ast.Attribute) and isinstance(t.value, ast.Name) and t.value.id == "self":
                        if t.attr.startswith("_"):
                            continue
                        val = node.value
                        mod = None
                        if isinstance(val, ast.Call):
                            r, p = chain(val.func)
                            if r in local_imports:
                                mod = local_imports[r]
                        if mod and capability_of(mod) != "core" and t.attr not in STATE_ATTR_CAP:
                            STATE_ATTR_CAP[t.attr] = (capability_of(mod), mod, f"controller/state.py:{node.lineno}")
                        elif t.attr not in STATE_ATTR_CAP:
                            CORE_STATE_ATTRS.add(t.attr)
    for attr, (cap, mod, loc) in sorted(STATE_ATTR_CAP.items()):
        if loc.startswith("controller/state.py"):
            add_edge(producer=cap, consumer="core", kind="shared-state", file="controller/state.py",
                     line=int(loc.rsplit(":", 1)[1]), proposed=f"{contract(cap)}#{short(mod)}",
                     symbol=f"state.{attr}", source="P5-state", producer_module=mod,
                     consumer_module="state",
                     detail=f"AppState.__init__ constructs {mod} object as state.{attr}")
    for attr in sorted(CORE_STATE_ATTRS):
        STATE_ATTR_CAP.setdefault(attr, ("core", "state", ""))
    for m in sorted(CORE_STATE_METHODS):
        STATE_ATTR_CAP.setdefault(m, ("core", "state", ""))
    for mod in sorted(MODULES):
        if mod in ("state", "main", "api"):
            continue
        ccap = capability_of(mod)
        tree = tree_of(mod)
        if tree is None or ccap is None:
            continue
        file = rel(MODULES[mod])
        for node in ast.walk(tree):
            if not isinstance(node, ast.Attribute) or node.attr not in STATE_ATTR_CAP:
                continue
            base = node.value
            bname = base.id if isinstance(base, ast.Name) else (
                base.attr if isinstance(base, ast.Attribute) and isinstance(base.value, ast.Name)
                and base.value.id == "self" else "")
            if bname not in STATE_NAMES:
                continue
            pcap, pmod, _ = STATE_ATTR_CAP[node.attr]
            if pcap == ccap:
                continue
            is_method = pcap == "core" and node.attr in CORE_STATE_METHODS
            add_edge(producer=pcap, consumer=ccap, kind="rpc" if is_method else "shared-state",
                     file=file, line=node.lineno,
                     proposed=f"{contract(pcap)}#{'state' if pmod == 'state' else short(pmod)}.{node.attr}",
                     symbol=f"state.{node.attr}", source="P5-state", producer_module=pmod,
                     consumer_module=mod,
                     detail=("AppState method" if is_method else "AppState attribute") + f" {node.attr}",
                     aggregator=mod.split(".")[0] in AGGREGATORS)


# ── Extra findings ───────────────────────────────────────────────────────────

def dangling_imports() -> list[dict]:
    """Imports of controller packages/modules whose target file does not exist."""
    out: list[dict] = []
    for mod in sorted(MODULES):
        tree = tree_of(mod)
        if tree is None:
            continue
        for node in ast.walk(tree):
            if isinstance(node, ast.ImportFrom) and not node.level and node.module:
                name = node.module[len("controller."):] if node.module.startswith("controller.") else node.module
                head = name.split(".")[0]
                if (head in PACKAGES or head in MODULES) and "." in name and not known(name):
                    out.append({"module": mod, "import": name,
                                "source": f"{rel(MODULES[mod])}:{node.lineno}"})
    return out


def orphan_subscriptions() -> list[dict]:
    consumers = {b["module"] for b in BUS_CONSUMERS}
    out = []
    seen = set()
    for mod, pat, file, line in sorted(set(CONSUMED)):
        if mod not in consumers or mod == "api" or (mod, pat) in seen:
            continue
        if not any(topic_matches(pat, t) for t in PRODUCED_TOPICS):
            seen.add((mod, pat))
            out.append({"module": mod, "topic": pat, "source": f"{file}:{line}"})
    return out


# ── Resolution application and graph ────────────────────────────────────────

HARD = ("rpc", "shared-state", "import")
REASSIGN: dict[str, tuple[str, str]] = {
    m: (cap, r["id"]) for r in RESOLUTION_TABLE for m, cap in sorted(r.get("reassign", {}).items())
}


def apply_splits(edges: list[dict]) -> list[dict]:
    """Re-attribute edges of split modules (capability_map.SPLITS) to the part involved.

    Consumer side: the part that uses the imported/called producer module
    (``Split.imports``); an import used by several parts yields one edge per
    part. Producer side: the part that exports the first symbol
    (``Split.symbols``)."""
    out: list[dict] = []
    for e in edges:
        cmod, pmod = e["consumer_module"], e["producer_module"]
        cbase = cmod.split("._")[0]
        consumers = [e["consumer"]]
        if cm.is_split(cbase) and e["consumer"] not in ("unattributed",):
            consumers = list(cm.import_consumer_capabilities(cbase, pmod))
        producer = e["producer"]
        if cm.is_split(pmod) and producer not in ("unattributed",):
            producer = cm.symbol_capability(pmod, e["symbol"])
        for c in consumers:
            e2 = dict(e)
            if c != e["consumer"] or producer != e["producer"]:
                e2["split_from"] = {"consumer": e["consumer"], "producer": e["producer"]}
            e2["consumer"], e2["producer"] = c, producer
            out.append(e2)
    return out


def mod_matches(want: str, have: str) -> bool:
    base = have.split("._")[0] if "._" in have else have
    return base == want or (want.endswith(".") and base.startswith(want))


def res_matches(m: dict, e: dict) -> bool:
    if m["consumer"] not in ("*", e["consumer"]) or m["producer"] not in ("*", e["producer"]):
        return False
    if "consumer_module" in m and not mod_matches(m["consumer_module"], e["consumer_module"]):
        return False
    if "producer_module" in m and not mod_matches(m["producer_module"], e["producer_module"]):
        return False
    if "symbol" in m and m["symbol"] not in e["symbol"]:
        return False
    return True


def resolved_cap(cap: str, module: str) -> tuple[str, str | None]:
    base = module.split("._")[0] if "._" in module else module
    if base in REASSIGN:
        return REASSIGN[base]
    return cap, None


def apply_resolutions(edges: list[dict]) -> None:
    for e in edges:
        if e["kind"] not in HARD:
            continue
        for r in RESOLUTION_TABLE:
            if any(res_matches(m, e) for m in r["match"]):
                e["resolution"] = r["id"]
                break
        if "resolution" in e:
            continue
        p, pr = resolved_cap(e["producer"], e["producer_module"])
        c, cr = resolved_cap(e["consumer"], e["consumer_module"])
        if (p, c) != (e["producer"], e["consumer"]):
            e["resolution"] = pr or cr
            e["resolved_producer"], e["resolved_consumer"] = p, c


def cap_graph(edges: list[dict], kinds=HARD, resolved=False) -> dict[str, set[str]]:
    g: dict[str, set[str]] = defaultdict(set)
    for e in edges:
        if e["kind"] not in kinds or e["aggregator"]:
            continue
        p, c = e["producer"], e["consumer"]
        if resolved and e.get("resolution"):
            if "resolved_producer" not in e:
                continue
            p, c = e["resolved_producer"], e["resolved_consumer"]
        if p == c or "core" in (p, c) or "unattributed" in (p, c):
            continue
        g[c].add(p)
    return g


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
    """Dependency depth layers (0 = no capability dependencies). Needs a DAG."""
    nodes = sorted(set(CAPABILITIES) - {"core"})
    depth: dict[str, int] = {}

    def d(v: str) -> int:
        if v not in depth:
            depth[v] = 0 if not g.get(v) else 1 + max(d(w) for w in sorted(g[v]))
        return depth[v]

    for v in nodes:
        d(v)
    out: dict[int, list[str]] = defaultdict(list)
    for v in nodes:
        out[depth[v]].append(v)
    return [sorted(out[k]) for k in sorted(out)]


# ── Main ─────────────────────────────────────────────────────────────────────

def build() -> dict:
    unassigned = sorted(m for m in MODULES if capability_of(m) is None)
    problems = cm.validate({m.split(".")[0] for m in MODULES}, MODULES)
    bad = sorted({v[0] for v in REASSIGN.values()} - set(CAPABILITIES))
    if bad or problems:
        raise SystemExit(f"capability table problems: {problems} unknown={bad}")
    stale: list[str] = []

    type_only = pass_imports()
    pass_wiring()
    pass_topics()
    attribute_api_topics()
    topic_edges()
    pass_state()

    edges = []
    for key in sorted(EDGES):
        e = dict(EDGES[key])
        e.pop("_loc")
        edges.append(e)
    edges = apply_splits(edges)
    apply_resolutions(edges)
    edges.sort(key=lambda e: (e["kind"], e["producer"], e["consumer"], e["source"], e["symbol"], e["topic"]))

    raw = cap_graph(edges)
    resolved = cap_graph(edges, resolved=True)
    events = cap_graph(edges, kinds=("event",))
    plan = {k: set(v) for k, v in PLAN_DEPENDENCIES.items()}
    corrected: dict[str, set[str]] = defaultdict(set)
    for c, ps in plan.items():
        for p in ps:
            if (c, p) not in PLAN_EDGES_DROPPED:
                corrected[c].add(p)
    for c, ps in resolved.items():
        corrected[c] |= ps
    inversions = [e for e in edges if e["kind"] in HARD and e["consumer"] == "core"
                  and e["producer"] != "core" and not e["aggregator"]]
    unresolved_inv = [e for e in inversions if not e.get("resolution")
                      or e.get("resolved_consumer") == "core" and e.get("resolved_producer") != "core"]
    used = {e["resolution"] for e in edges if e.get("resolution")}
    unused = sorted(r["id"] for r in RESOLUTION_TABLE
                    if r["id"] not in used and not r.get("applied_in_table"))
    gate = {
        "unassigned_modules": len(unassigned),
        "resolved_sccs": sccs(resolved),
        "corrected_table_sccs": sccs(corrected),
        "unresolved_core_inversions": len(unresolved_inv),
        "unused_resolutions": unused,
    }
    gate["pass"] = (not unassigned and not gate["resolved_sccs"] and not gate["corrected_table_sccs"]
                    and not unresolved_inv and not unused)

    defined = set(APPSTATE_METHODS) | set(STATE_ATTR_CAP)
    cls = find_class("state", "AppState")
    if cls is not None:
        for n in ast.walk(cls):
            if (isinstance(n, ast.Attribute) and isinstance(n.value, ast.Name) and n.value.id == "self"
                    and isinstance(n.ctx, ast.Store)):
                defined.add(n.attr)
    undefined: dict[str, set[str]] = defaultdict(set)
    for e in edges:
        if e["producer_module"] == "state" and e["symbol"].startswith("state."):
            member = e["symbol"].split(".")[1]
            if member not in defined and not member.startswith("<"):
                undefined[member].add(f"{e['consumer_module']} ({e['source']})")

    def dump(g: dict[str, set[str]]) -> dict[str, list[str]]:
        return {k: sorted(v) for k, v in sorted(g.items()) if v}

    return {
        "schema": SCHEMA,
        "generator": "tools/controller_migration/callback_graph.py",
        "inventory": cm.inventory(),
        "conventions": {
            "direction": "consumer depends on producer",
            "rpc": "org.ozma.controller.<producer>/1#<module>.<member>",
            "event": "org.ozma.controller.<producer>/1/<topic>",
            "hard_kinds": list(HARD),
            "graph_excludes": "core (root), aggregator consumers (api, main, mcp_server, graphql_api, gql)",
        },
        "gate": gate,
        "modules": {m: capability_of(m) for m in sorted(MODULES)},
        "module_owner_source": "tools/controller_migration/capability_map.py",
        "split_modules": sorted(cm.SPLITS),
        "unassigned_modules": unassigned,
        "stale_table_entries": stale,
        "type_checking_imports_skipped": len(type_only),
        "dangling_imports": dangling_imports(),
        "bus_publishers": sorted(BUS_PUBLISHERS, key=lambda d: (d["capability"], d["module"], d["source"])),
        "bus_consumers": sorted(BUS_CONSUMERS, key=lambda d: (d["capability"], d["module"], d["source"])),
        "orphan_subscriptions": orphan_subscriptions(),
        "state_members_undefined": {k: sorted(v) for k, v in sorted(undefined.items())},
        "unowned_glue": sorted(UNOWNED_GLUE),
        "topics": {t: [{"capability": c, "module": m, "source": l} for c, m, l in sorted(ps)]
                   for t, ps in sorted(PRODUCED_TOPICS.items())},
        "resolutions": RESOLUTION_TABLE,
        "plan_edges_dropped": [{"consumer": c, "producer": p, "reason": r}
                               for (c, p), r in sorted(PLAN_EDGES_DROPPED.items())],
        "graph": {
            "raw": dump(raw),
            "resolved": dump(resolved),
            "events": dump(events),
            "plan": dump(plan),
            "corrected_table": dump(corrected),
            "raw_sccs": sccs(raw),
            "resolved_sccs": sccs(resolved),
            "resolved_layers": layers(resolved) if not sccs(resolved) else [],
            "corrected_layers": layers(corrected) if not sccs(corrected) else [],
        },
        "edges": edges,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    ap.add_argument("--out-dir", type=Path, default=DEFAULT_OUT,
                    help="directory for callback-graph.json and callback-graph.md")
    ap.add_argument("--check", action="store_true", help="exit 1 if the outputs are stale")
    args = ap.parse_args(argv)
    report = build()
    js = json.dumps(report, indent=1, ensure_ascii=False) + "\n"
    md = render_md(report)
    jp, mp = args.out_dir / "callback-graph.json", args.out_dir / "callback-graph.md"
    if args.check:
        ok = jp.exists() and jp.read_text(encoding="utf-8") == js and mp.exists() \
            and mp.read_text(encoding="utf-8") == md
        print("up to date" if ok else "stale")
        return 0 if ok else 1
    args.out_dir.mkdir(parents=True, exist_ok=True)
    jp.write_text(js, encoding="utf-8")
    mp.write_text(md, encoding="utf-8")
    g = report["gate"]
    print(f"edges={len(report['edges'])} raw_sccs={len(report['graph']['raw_sccs'])} "
          f"resolved_sccs={len(g['resolved_sccs'])} corrected_table_sccs={len(g['corrected_table_sccs'])} "
          f"unresolved_core_inversions={g['unresolved_core_inversions']} "
          f"unused_resolutions={g['unused_resolutions']} gate={'pass' if g['pass'] else 'fail'}")
    return 0 if g["pass"] else 1


# ── Markdown ─────────────────────────────────────────────────────────────────

def esc(s: str) -> str:
    return str(s).replace("|", "\\|")


def _locs(items: list[str], n: int = 3) -> str:
    items = sorted(set(items))
    more = f" (+{len(items) - n})" if len(items) > n else ""
    return ", ".join(f"`{i}`" for i in items[:n]) + more


def _adj(g: dict[str, list[str]]) -> list[str]:
    out = []
    for c in sorted(set(CAPABILITIES) - {"core"}):
        deps = g.get(c, [])
        out.append(f"| {c} | {', '.join(deps) if deps else '(none)'} |")
    return out


def render_md(r: dict) -> str:
    E = r["edges"]
    g = r["graph"]
    gate = r["gate"]
    res_by_id = {x["id"]: x for x in r["resolutions"]}
    L: list[str] = []
    w = L.append
    w("# Controller callback graph (plan node A2)")
    w("")
    w("Generated by `tools/controller_migration/callback_graph.py` from the controller sources "
      "(static `ast` analysis; nothing is imported or run). Do not edit by hand. Regenerate with:")
    w("")
    w("```")
    w("python3 tools/controller_migration/callback_graph.py")
    w("```")
    w("")
    w("Machine-readable edges: `callback-graph.json` in this directory.")
    w("")
    # Gate
    w("## Gate")
    w("")
    ev = [e for e in E if e["kind"] == "event"]
    rpc = [e for e in E if e["kind"] == "rpc"]
    w(f"Result: **{'pass' if gate['pass'] else 'fail'}**.")
    w("")
    w(f"- Modules assigned: {len(r['modules'])}; unassigned: {gate['unassigned_modules']}.")
    w(f"- Edges: {len(E)} ({len(ev)} event, {len(rpc)} rpc, "
      f"{sum(e['kind'] == 'shared-state' for e in E)} shared-state, "
      f"{sum(e['kind'] == 'import' for e in E)} import). Every cross-capability event and RPC is "
      "listed below with its producer and consumers.")
    w(f"- Raw capability graph: {len(g['raw_sccs'])} cycle(s) (strongly connected components).")
    w(f"- After resolutions RES-01..RES-{len(r['resolutions']):02d}: "
      f"{len(gate['resolved_sccs'])} cycle(s) in the code graph, "
      f"{len(gate['corrected_table_sccs'])} in the corrected plan table, "
      f"{gate['unresolved_core_inversions']} unresolved core -> capability edge(s).")
    w("")
    # Conventions
    w("## Method and conventions")
    w("")
    w("- Direction: the **consumer depends on the producer**. RPC: producer serves the call. "
      "Event: producer publishes, consumer subscribes. Shared state / import: producer owns the "
      "state or code.")
    w("- Proposed names: RPC `org.ozma.controller.<producer>/1#<module>.<member>`; event topic "
      "`org.ozma.controller.<producer>/1/<topic>`. The `<module>.<member>` part is the current "
      "Python name, kept so each row can be traced; K-x nodes choose the final member names.")
    w("- Passes: P2 imports between modules (TYPE_CHECKING imports skipped: "
      f"{r['type_checking_imports_skipped']}); P3 wiring in `main.run()` and `api.build_app()` "
      "(constructor/method injection traced into the receiving class to the methods it calls, "
      "attribute injection, callbacks, glue tasks); P4 event topics emitted and tested; "
      "P5 `AppState` attributes.")
    w("- The dependency graph uses hard edges (`rpc`, `shared-state`, `import`). Events do not "
      "create a capability dependency: topic schemas are declared in the publisher's manifest "
      "and routed by the core bus (B5). `core` is the root and is left out of the graph; "
      "`core` -> capability edges are listed separately as inversions. Edges whose consumer is "
      "an aggregator (`api`, `main`, `mcp_server`, `graphql_api`, `gql`) are reported but not "
      "counted, since aggregators read the capability registry in the target design.")
    w("- `api.py` route handlers are not analysed for coupling: route ownership is A1's map. "
      "Only `build_app()` wiring and the event pump are.")
    w("")
    # Events
    w("## Cross-capability events")
    w("")
    w("### Callbacks and direct subscriptions")
    w("")
    w("| Proposed topic | Producer | Consumer: handler call | Sources | Pass |")
    w("|---|---|---|---|---|")
    grp: dict[tuple, dict] = {}
    for e in ev:
        if e["topic"] == "*" and e["consumer"] == "core":
            continue
        k = (e["proposed"], e["producer"])
        d = grp.setdefault(k, {"cons": set(), "src": [], "pass": set()})
        d["cons"].add(f"{e['consumer']}: `{e['symbol']}`")
        d["src"].append(e["source"])
        d["pass"].add(e["pass"])
    for (prop, prod), d in sorted(grp.items()):
        w(f"| `{esc(prop)}` | {prod} | {esc('; '.join(sorted(d['cons'])))} | {_locs(d['src'])} | "
          f"{', '.join(sorted(d['pass']))} |")
    w("")
    w("`core: state.events.put` means the callback republishes the event on `AppState.events` "
      "(WebSocket broadcast, GraphQL subscriptions, control-surface trigger rules). "
      "`org.ozma.controller.core/1/*` delivered to `controls.on_event` is the event pump in "
      "`api.py`: control-surfaces trigger rules subscribe to every topic.")
    w("")
    w("### Publishers on the shared core bus (`event_queue=state.events`)")
    w("")
    w("| Producer | Modules | Topics emitted by those modules | Sources |")
    w("|---|---|---|---|")
    pubs: dict[str, dict] = {}
    for b in r["bus_publishers"]:
        d = pubs.setdefault(b["capability"], {"mods": set(), "src": []})
        d["mods"].add(b["module"])
        d["src"].append(b["source"])
    for cap, d in sorted(pubs.items()):
        topics = sorted(t for t, ps in r["topics"].items() if any(p["module"] in d["mods"] for p in ps))
        w(f"| {cap} | {', '.join(sorted(d['mods']))} | {esc(', '.join(topics)) or '(dynamic)'} | "
          f"{_locs(d['src'])} |")
    w("")
    w("### Topic catalogue")
    w("")
    w("Every topic string found on an emitter call (`put`, `_emit`, `_fire_event`, `on_event`, "
      "...), with its producer. Topics emitted only from `api.py` route code get the producer from "
      "the topic prefix.")
    w("")
    w("| Producer | Topics |")
    w("|---|---|")
    byp: dict[str, set[str]] = defaultdict(set)
    for t, ps in r["topics"].items():
        for p in ps:
            byp[p["capability"]].add(t)
    for cap, ts in sorted(byp.items()):
        w(f"| {cap} | {esc(', '.join(sorted(ts)))} |")
    w("")
    # RPCs
    w("## Cross-capability RPCs")
    w("")
    w("Calls between capabilities (core excluded as producer; see the next table). "
      "`<reference>` means the object is stored or passed on and no method call was found "
      "statically; the K-x node must name the members.")
    w("")
    w("| Proposed RPC | Producer | Consumers (module) | Source | Via | Resolution |")
    w("|---|---|---|---|---|---|")
    rg: dict[tuple, dict] = {}
    for e in rpc:
        if e["producer"] == "core" or e["aggregator"]:
            continue
        k = (e["producer"], e["proposed"])
        d = rg.setdefault(k, {"cons": set(), "src": [], "via": set(), "res": set()})
        d["cons"].add(f"{e['consumer']} ({e['consumer_module']})")
        d["src"].append(e["source"])
        d["via"].add(e["pass"])
        if e.get("resolution"):
            d["res"].add(e["resolution"])
    for (prod, prop), d in sorted(rg.items()):
        w(f"| `{esc(prop)}` | {prod} | {esc(', '.join(sorted(d['cons'])))} | {_locs(d['src'], 2)} | "
          f"{', '.join(sorted(d['via']))} | {', '.join(sorted(d['res'])) or '-'} |")
    w("")
    w("### Core surface used by capabilities")
    w("")
    w("`AppState` members and core objects that capabilities read or call. These become core "
      "RPCs (`org.ozma.controller.core/1#...`) or core events in C2/C6.")
    w("")
    w("| Core member | Kind | Consumers |")
    w("|---|---|---|")
    cg: dict[tuple, set[str]] = defaultdict(set)
    for e in E:
        if e["producer"] == "core" and e["kind"] in ("rpc", "shared-state") and not e["aggregator"]:
            cg[(e["symbol"], e["kind"])].add(e["consumer"])
    for (sym, kind), cons in sorted(cg.items()):
        w(f"| `{esc(sym)}` | {kind} | {', '.join(sorted(cons))} |")
    w("")
    agg = [e for e in E if e["aggregator"] and e["producer"] != "core"]
    w("### Aggregator reads (not counted in the graph)")
    w("")
    ag: dict[str, set[str]] = defaultdict(set)
    for e in agg:
        ag[e["consumer_module"]].add(f"{e['producer']}:{e['producer_module']}")
    for m, ps in sorted(ag.items()):
        w(f"- `{m}` reads {', '.join(sorted(ps))}.")
    w("")
    # Shared state
    w("## Shared state")
    w("")
    ss = [e for e in E if e["kind"] == "shared-state" and e["producer"] != "core"]
    if ss:
        w("| State | Owner | Holder / reader | Source | Resolution |")
        w("|---|---|---|---|---|")
        for e in ss:
            w(f"| `{esc(e['symbol'])}` | {e['producer']} ({e['producer_module']}) | "
              f"{e['consumer']} ({e['consumer_module']}) | `{e['source']}` | {e.get('resolution', '-')} |")
        w("")
    sg = [e for e in E if e["kind"] == "shared-state" and e["pass"] == "P2-import"]
    w(f"Module-level mutable globals or singleton accessors imported across capabilities: "
      f"{len(sg)}." + (" " + ", ".join(f"`{e['symbol']}` ({e['source']})" for e in sg) if sg else
                       " Cross-module singletons are confined to one capability; the coupling runs "
                       "through objects passed in by `main.py` and through `AppState`."))
    w("")
    # Imports
    w("## Imports between capabilities")
    w("")
    w("| Consumer | Producer | Imports (module: symbols) | Resolution |")
    w("|---|---|---|---|")
    ig: dict[tuple, dict] = {}
    for e in E:
        if e["kind"] != "import" or e["aggregator"]:
            continue
        d = ig.setdefault((e["consumer"], e["producer"]), {"items": [], "res": set()})
        syms = e["symbol"] if len(e["symbol"]) < 60 else e["symbol"][:57] + "..."
        d["items"].append(f"{e['consumer_module']} -> {e['producer_module']}: {syms} (`{e['source']}`)")
        if e.get("resolution"):
            d["res"].add(e["resolution"])
    for (c, p), d in sorted(ig.items()):
        w(f"| {c} | {p} | {esc('<br>'.join(sorted(d['items'])))} | {', '.join(sorted(d['res'])) or '-'} |")
    w("")
    # Bus findings
    w("## Findings on the current event path")
    w("")
    w("- `AppState.events` is one `asyncio.Queue` with several competing consumers. Each event "
      "is delivered to exactly one of them, so WebSocket clients, GraphQL subscriptions, control "
      "trigger rules and onboarding each see an arbitrary subset. Consumers:")
    for b in r["bus_consumers"]:
        w(f"  - {b['capability']} `{b['module']}` reads `{b['queue']}` at `{b['source']}`")
    w("  B5 must provide fan-out; this is a behaviour fix the cutover will expose.")
    if r["orphan_subscriptions"]:
        w("- Subscriptions to topics that nothing emits:")
        for o in r["orphan_subscriptions"]:
            w(f"  - `{o['topic']}` in `{o['module']}` (`{o['source']}`)")
    if r["state_members_undefined"]:
        w("- `AppState` members read by capabilities that `AppState` never defines (set nowhere in "
          "`state.py` or `main.py`; the reads fail or rely on `getattr` defaults):")
        for m, users in r["state_members_undefined"].items():
            w(f"  - `state.{m}`: {', '.join(users)}")
    if r["dangling_imports"]:
        w("- Imports of controller modules that do not exist (the code path always fails):")
        for d in r["dangling_imports"]:
            w(f"  - `{d['import']}` in `{d['module']}` (`{d['source']}`)")
    w("- `NotificationManager.on_event` and `ControlManager.on_event` are rule-based wildcard "
      "subscribers called directly (`notifier.on_event(...)` from ITSM, TestRunner, LicenseManager, "
      "OCR and e-mail callbacks). In the target they subscribe on the bus with their rule "
      "filters, which also removes the msp-it/rpa-vision/security-filtering -> observability "
      "RPCs. This is recommended, not needed for acyclicity, so the graph keeps those edges.")
    if r["unowned_glue"]:
        w("- Glue tasks without an owner: " + ", ".join(f"`{x}`" for x in r["unowned_glue"]))
    w("")
    # Graph
    w("## Capability dependency graph")
    w("")
    w("Consumer -> producers it depends on (hard edges, after resolutions). Core is implicit "
      "for every capability.")
    w("")
    w("| Capability | Depends on (resolved code graph) |")
    w("|---|---|")
    L.extend(_adj(g["resolved"]))
    w("")
    if g["resolved_layers"]:
        w("Layers (each capability depends only on earlier layers):")
        w("")
        for i, layer in enumerate(g["resolved_layers"]):
            w(f"{i}. {', '.join(layer)}")
        w("")
    w("Raw graph before resolutions:")
    w("")
    w("| Capability | Depends on (raw) |")
    w("|---|---|")
    L.extend(_adj(g["raw"]))
    w("")
    w("Event subscriptions (subscriber -> publisher; not dependencies):")
    w("")
    w("| Subscriber | Publishers |")
    w("|---|---|")
    for c, ps in sorted(g["events"].items()):
        w(f"| {c} | {', '.join(ps)} |")
    w("")
    # Plan comparison
    w("## Comparison with the plan's contract dependency table")
    w("")
    w("| Capability | Plan | Code (resolved) | Missing in code | Extra in code | Corrected row |")
    w("|---|---|---|---|---|---|")
    for c in sorted(set(CAPABILITIES) - {"core"}):
        plan = set(g["plan"].get(c, []))
        code = set(g["resolved"].get(c, []))
        corr = g["corrected_table"].get(c, [])
        if c == "plugins":
            plan_s = "B2 + extended capabilities"
        else:
            plan_s = ", ".join(sorted(plan)) or "none"
        w(f"| {c} | {plan_s} | {', '.join(sorted(code)) or 'none'} | "
          f"{', '.join(sorted(plan - code)) or '-'} | {', '.join(sorted(code - plan)) or '-'} | "
          f"{', '.join(corr) or 'none (root)'} |")
    w("")
    w("Plan edges the code contradicts (dropped from the corrected row):")
    w("")
    for d in r["plan_edges_dropped"]:
        w(f"- {d['consumer']} -> {d['producer']}: {d['reason']}")
    w("")
    w("Plan edges with no code evidence that the corrected table keeps (they describe the "
      "target, e.g. node access moving behind nodes-proxy): "
      + ", ".join(f"{c} -> {p}" for c in sorted(g["plan"]) for p in g["plan"][c]
                  if p not in g["resolved"].get(c, [])
                  and (c, p) not in {(d['consumer'], d['producer']) for d in r['plan_edges_dropped']})
      + ".")
    w("")
    if g["corrected_layers"]:
        w("Corrected table layers:")
        w("")
        for i, layer in enumerate(g["corrected_layers"]):
            w(f"{i}. {', '.join(layer)}")
        w("")
    # Cycles
    w("## Cycles and resolutions")
    w("")
    w("Cycles in the raw graph (strongly connected components) and the edges inside each:")
    w("")
    for comp in g["raw_sccs"]:
        w(f"### {' / '.join(comp)}")
        w("")
        w("| Consumer -> producer | Edges (module: symbol) | Resolution |")
        w("|---|---|---|")
        pairs: dict[tuple, dict] = {}
        for e in E:
            if (e["kind"] in HARD and not e["aggregator"] and e["producer"] in comp
                    and e["consumer"] in comp and e["producer"] != e["consumer"]):
                d = pairs.setdefault((e["consumer"], e["producer"]), {"items": set(), "res": set()})
                d["items"].add(f"{e['consumer_module']}: {e['symbol']}")
                d["res"].add(e.get("resolution") or "kept")
        for (c, p), d in sorted(pairs.items()):
            items = sorted(d["items"])
            more = f" (+{len(items) - 6})" if len(items) > 6 else ""
            w(f"| {c} -> {p} | {esc('; '.join(items[:6]))}{more} | {', '.join(sorted(d['res']))} |")
        w("")
    w("### Resolutions")
    w("")
    w("| Id | Action | Change | Edges resolved |")
    w("|---|---|---|---|")
    cnt: dict[str, int] = defaultdict(int)
    for e in E:
        if e.get("resolution"):
            cnt[e["resolution"]] += 1
    for x in r["resolutions"]:
        w(f"| {x['id']} | {x['action']} | **{esc(x['summary'])}.** {esc(x['detail'])} | {cnt[x['id']]} |")
    w("")
    w("### Core -> capability inversions")
    w("")
    w("Core must not depend on a capability. Each edge below would be a cycle through core.")
    w("")
    w("| Core module | Capability (module) | Symbol | Source | Resolution |")
    w("|---|---|---|---|---|")
    for e in E:
        if e["kind"] in HARD and e["consumer"] == "core" and e["producer"] != "core" and not e["aggregator"]:
            w(f"| {e['consumer_module']} | {e['producer']} ({e['producer_module']}) | "
              f"`{esc(e['symbol'][:60])}` | `{e['source']}` | {e.get('resolution', '**unresolved**')} |")
    w("")
    # Assignment
    w("## Module assignment decisions")
    w("")
    w("Module owners come from the shared table in `tools/controller_migration/capability_map.py` "
      "(also used by A1's ownership map); its decisions and reasons are summarised in "
      "`capability-map.md`. Split modules (edges re-attributed to the part involved): "
      + ", ".join(f"`{m}`" for m in r["split_modules"]) + ". Resolutions applied in the table: "
      + ", ".join(f"{x['id']}" for x in r["resolutions"] if x.get("applied_in_table")) + ".")
    w("")
    w("## Limitations")
    w("")
    w("- Static analysis. Objects reached through `getattr`, dynamic dispatch or containers are "
      "missed; injected objects whose methods could not be traced are listed as `<reference>`.")
    w("- `self.state` / `state` receivers are assumed to be `AppState`.")
    w("- Event consumption is found from string comparisons, `startswith` prefixes and topic-keyed "
      "dicts in bus consumers. User-configured rules (notification rules, control trigger rules) "
      "subscribe at runtime and are represented as wildcard subscriptions.")
    w("- Route-handler coupling inside `api.py` is A1's ownership map, not this graph.")
    w("")
    return "\n".join(L)


if __name__ == "__main__":
    sys.exit(main())
