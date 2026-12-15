#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Controller ownership map generator (migration plan node A1).

Maps every OpenAPI path in the union of the pinned ``docs/openapi-controller.json``
and the working-tree ``docs/controller-migration/openapi-working-tree.json``
(written by ``openapi_working_tree.py``) to:

    path -> handler function (file:line) -> controller modules reached -> owner capability

and maps every ``controller/*.py`` module (plus controller sub-packages and
module directories) to exactly one capability, using the shared table in
``capability_map.py``. Each path is marked ``pinned`` or ``working-tree-only``.

Static analysis only: the controller is parsed with ``ast`` and never imported.
Output is deterministic (sorted, no timestamps).

Usage::

    python3 tools/controller_migration/ownership_map.py           # write outputs
    python3 tools/controller_migration/ownership_map.py --check   # exit 1 if outputs differ

How "modules reached" is computed for one handler:

* Every free name the handler loads is resolved through, in order, the
  enclosing factory function (``build_app`` / ``build_router``) scope
  (parameters, local assignments, nested helper functions, function-level
  imports) and then the module scope (imports, top-level functions/classes,
  module-level assignments).  Imports inside the handler count directly.
* Factory parameters resolve through their type annotation; ``build_app``
  parameters typed ``Any`` resolve through the matching ``build_app(...)``
  argument in ``controller/main.py`` (the constructor that produced it), and
  finally through ``PARAM_MODULE_OVERRIDES``.
* Nested helpers and module-level helpers are followed transitively.
* For routers defined outside ``api.py`` the defining module is always reached.

Owner rule for one operation (first match wins):

1. ``PATH_OWNER_OVERRIDES`` (explicit resolutions, reviewable below).
2. Handler defined outside ``api.py``: capability of the defining module; for
   a split module (``capability_map.SPLITS``) the route-level owner.
3. Exactly one non-core capability reached: that capability.
4. More than one non-core capability reached: the prefix capability from
   ``PREFIX_OWNER`` if it is among them, otherwise the capability of the
   first-referenced non-core module in the handler body.  The path is listed
   as ``multi_owner``.
5. Only core reached: ``PREFIX_OWNER`` if the prefix maps to a capability,
   otherwise ``core``.

A path's owner is the owner shared by all its operations; if operations
disagree, the ``PREFIX_OWNER`` capability wins (or the first operation's).
"""

from __future__ import annotations

import argparse
import ast
import json
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CONTROLLER = REPO / "controller"
OPENAPI = REPO / "docs" / "openapi-controller.json"
OPENAPI_WORKING = REPO / "docs" / "controller-migration" / "openapi-working-tree.json"
OUT_DIR = REPO / "docs" / "controller-migration"
OUT_JSON = OUT_DIR / "ownership-map.json"
OUT_MD = OUT_DIR / "ownership-map.md"

sys.path.insert(0, str(Path(__file__).resolve().parent))
import capability_map as cm  # noqa: E402  (shared module -> capability table)

CORE = cm.CORE
CAPABILITIES = cm.CAPABILITIES
ALL_OWNERS = cm.ALL_OWNERS

# Directories under controller/ that are not modules (data, tests, assets).
SKIP_DIRS = {"tests", "__pycache__", "static", "ui"}

# build_app-scope names whose reach is pinned by hand, with the reason.
# _signing_key falls back to MeshCA.controller_keypair (pairing.py) when no
# dedicated JWT keypair is passed; that is controller identity key material,
# which the plan keeps in the core key store, not a mesh-connect dependency.
NAME_REACH_OVERRIDES: dict[str, tuple[str, ...]] = {
    "_signing_key": ("auth", "key_store"),
    "_verify_key": ("auth", "key_store"),
}

# build_app parameters that neither their annotation nor main.py resolves.
PARAM_MODULE_OVERRIDES: dict[str, tuple[str, ...]] = {
    "media_workflow_runtime": ("media_workflow_runtime",),
    "display_config": ("display_config",),
    "workflow_host": ("workflow_host",),
    "mobile_enrollment": ("mobile_enrollment",),
    "component_manager": ("component_manager",),
    "cloud_drive_manager": ("cloud_drive",),
    "mesh_sync_manager": ("mesh_sync",),
    "storage_index_manager": ("storage_index",),
    "app_registry": ("ozma_apps",),
    "jwt_keypair": ("auth",),
    "node_api_token": ("node_auth",),
    "supervisor_status_url": (),
    "supervisor_status_token": (),
    "webrtc_ice_servers": ("turn_credentials",),
}

# First path segment after /api/v1/ (or first segment for non-/api/v1 paths)
# -> capability.  Used to break ties and to place core-only handlers.
PREFIX_OWNER: dict[str, str] = {
    ".well-known": "identity-services", "auth": CORE, "console": "remote-access",
    "health": CORE, "invite": CORE, "metrics": "observability",
    "portal": "msp-it", "terminal": "remote-access",
    "agent": "rpa-vision", "alerts": "observability", "approvals": "rpa-vision",
    "apps": "screens", "asset-db": "screens", "audio": "audio",
    "audio-fabric": "audio", "audit": CORE, "auto-configure": "discovery",
    "automation": "automation", "backup": "storage-backup",
    "bluetooth": "power-devices", "broadcast": "broadcast",
    "cam-recording": "cameras", "camera-connect": "cameras",
    "cameras": "cameras", "campaigns": "automation",
    "captures": "video-streams", "clipboard": "input",
    "cloud-backup": "storage-backup", "cloud-drive": "storage-backup",
    "codecs": "video-streams", "compliance": "security-filtering",
    "components": CORE, "connect": "mesh-connect", "controls": "control-surfaces",
    "ddns": "network-services", "descriptions": "observability",
    "display": "screens", "display-topology": "screens",
    "dlp": "security-filtering", "dns": "network-services",
    "dns-filter": "security-filtering", "doorbell": "cameras",
    "edge-crossing": "input", "email-security": "security-filtering",
    "esphome": "home-iot", "executions": "automation",
    "failover": "network-services", "file-sharing": "storage-backup",
    "frigate": "cameras", "graph": "video-streams", "grid": "grid",
    "guacamole": "remote-access", "guests": CORE,
    "hardware-parity": "power-devices", "input": "input", "iot": "home-iot",
    "itsm": "msp-it", "jobs": "automation", "kdeconnect": "home-iot",
    "keyboards": "input", "keys": CORE, "layouts": "screens",
    "licenses": "msp-it", "macros": "input", "maintenance": "automation",
    "mdm": "msp-it", "media": "media", "meeting": "observability",
    "mesh": "mesh-connect", "mesh-sync": "storage-backup", "mobile": "mesh-connect",
    "monitoring": "observability", "moonlight": "broadcast",
    "motion": "power-devices", "msp": "msp-it", "my": CORE,
    "network": "observability", "network-scan": "network-services",
    "node-components": "msp-it", "nodes": "nodes-proxy",
    "notifications": "observability", "ocr": "rpa-vision",
    "ocr-triggers": "rpa-vision", "overlays": "video-streams",
    "parental": "security-filtering", "paste": "input",
    "paste-typing": "input", "peers": "mesh-connect",
    "peripheral-mesh": "input", "profiles": "automation",
    "provisioning": "msp-it", "proxy": "network-services",
    "publish": "network-services", "push": "mesh-connect",
    "recording": "cameras", "remote": "remote-access",
    "remote-control": "nodes-proxy", "replay": "broadcast", "rgb": "home-iot",
    "router": "network-services", "routes": "video-streams",
    "routing": "video-streams", "saas": "msp-it", "scenarios": "automation",
    "schedule": "automation", "scheduler": "automation", "screen": "rpa-vision",
    "screens": "screens", "seats": CORE, "security": "mesh-connect",
    "services": "network-services", "session-recording": "broadcast",
    "shares": CORE, "software": "msp-it", "spatial-runtime": "screens",
    "speedtest": "network-services", "status": CORE,
    "storage": "storage-backup", "streaming": "broadcast",
    "streams": "video-streams", "subdomain": "mesh-connect",
    "supervisor": CORE, "testbench": "rpa-vision", "tests": "rpa-vision",
    "text_capture": "rpa-vision", "threat": "security-filtering",
    "trigger-fabric": "automation", "tunnels": "mesh-connect",
    "turn": "mesh-connect", "ups": "power-devices", "users": CORE,
    "vault": "identity-services", "vision": "rpa-vision",
    "webrtc": "video-streams", "wg": "mesh-connect",
    "widget-packs": "screens", "wifi-ap": "network-services",
    "wifi-audio": "audio", "workflows": "automation", "zfs": "storage-backup",
    "voice": "voice", "app-host": "screens", "update": "msp-it", "transcription": "voice", "ui": CORE, "graphiql": CORE,
}

# Explicit per-path owner resolutions (regex on the OpenAPI path).
# Used where module reach is ambiguous or misleading; each has a reason.
PATH_OWNER_OVERRIDES: tuple[tuple[str, str, str], ...] = (
    # Node registry, registration, heartbeat, tokens, ownership, sharing,
    # seats and session/focus stay in the core (plan "What stays in the core").
    # onboard/register-phone are not here: they are served by mobile_enrollment
    # from its own store (split default: mesh-connect).
    (r"^/api/v1/nodes$", CORE, "node registry"),
    (r"^/api/v1/nodes/(register|heartbeat)$", CORE, "node registration/heartbeat"),
    (r"^/api/v1/nodes/\{node_id\}$", CORE, "node registry"),
    (r"^/api/v1/nodes/\{node_id\}/(token|owner|machine_class|seats|activate)$", CORE,
     "node token/ownership/seat/focus"),
    (r"^/api/v1/nodes/\{node_id\}/(sharing|sessions|session-availability|setup-plans)(/|$)", CORE,
     "node sharing, sessions and Setup session plans"),
    # Controller status is a core aggregator; active scenario is read by RPC.
    (r"^/api/v1/status$", CORE, "core status aggregator"),
    # Connect is a client library here; the route belongs to its domain.
    (r"^/api/v1/audio/room-correction/contribute$", "audio", "room correction upload via Connect"),
    (r"^/api/v1/dns/challenge$", "network-services", "DNS-01 challenge via Connect"),
    # OCR on a capture is text capture, like /captures/{id}/text; keeps
    # rpa-vision -> video-streams one-way (video-streams -> rpa-vision would
    # close a cycle).
    (r"^/api/v1/captures/\{source_id\}/ocr$", "rpa-vision", "OCR over a capture (text_capture)"),
    # The movie-watch store is voice (media_watch_runtime, A2 RES-07); the
    # cancel route is already voice by module reach.
    (r"^/api/v1/media/movie-watches$", "voice", "voice movie-watch store (media_watch_runtime)"),
)

# Specific resolution notes for cross-capability paths (regex -> note).  Paths
# without a note get the generic resolution: owner keeps the route; calls into
# the other capabilities' modules become core-routed rpc calls.
# Resolution kinds: "rpc" = the owner depends on the callee's contract;
# "event" = the owner publishes and the callee subscribes (no dependency);
# "hook" = the owner (core) exposes an extension point that the callee
# registers a provider with (callee -> core dependency only); "aggregator" =
# core reads the capability registry (plan: health, GraphQL, MCP); "contract"
# = shared code moves to the SDK. Default: rpc.
GENERIC_NOTE = ("Owner keeps the route; calls into the listed modules become core-routed rpc "
                "to their capability.")
RESOLUTION_NOTES: tuple[tuple[str, dict[str, str], str], ...] = (
    (r"^/api/v1/nodes/register$",
     {"mesh-connect": "hook", "video-streams": "event"},
     "Core keeps registration. Mesh CA certificate and TURN credential issuance become "
     "providers that mesh-connect registers on the core extension point "
     "`org.ozma.controller.core/1#node.registration_enrichers` (the response omits those fields "
     "when mesh-connect is not running); stream setup becomes the `node.registered` event "
     "consumed by video-streams."),
    (r"^/api/v1/nodes/\{node_id\}/token$", {"video-streams": "event"},
     "Core keeps tokens. Stream credential refresh becomes a `node.token_changed` event "
     "consumed by video-streams."),
    (r"^/api/v1/status$", {"automation": "aggregator"},
     "Core aggregates; automation contributes the active scenario and workflow status to the "
     "capability registry's status view (no core -> automation dependency)."),
    (r"^/api/v1/node-components/", {"screens": "contract"},
     "asset_trust.domain_separated_v2_message moves to the SDK signing crate (A2 RES-14)."),
    (r"^/api/v1/hardware-parity/", {},
     "hardware_parity_api is split per route (capability_map.SPLITS); node calls go through "
     "nodes-proxy rpc (node_parity_client)."),
    (r"^/api/v1/remote/(sessions|\{node_id\}/privacy|\{session_id\}/(approve|reject))$", {},
     "Approval notifications become rpc to observability (notifications.send); A2 recommends a "
     "`remote.session_*` event instead."),
    (r"^/api/v1/(moonlight|session-recording|controls/hotkey)", {},
     "Scenario lookup becomes rpc to automation (scenarios.get/list); activation is core "
     "focus (A2 RES-03)."),
    (r"^/api/v1/(audio/room-correction|failover/sync|zfs/managed|keys/(backup|restore)|dns/challenge)", {},
     "Connect cloud calls become rpc to mesh-connect (connect.*)."),
    (r"^/api/v1/spatial-runtime/", {},
     "spatial_runtime is split per route (capability_map.SPLITS)."),
)

ROUTE_VERBS = {"get", "post", "put", "patch", "delete", "head", "options", "websocket", "api_route"}


# ---------------------------------------------------------------------------
# Module discovery
# ---------------------------------------------------------------------------

def discover_modules() -> dict[str, str]:
    """Return module key -> relative path (file or directory)."""
    mods: dict[str, str] = {}
    for p in sorted(CONTROLLER.glob("*.py")):
        mods[p.stem] = str(p.relative_to(REPO))
    for d in sorted(CONTROLLER.iterdir()):
        if not d.is_dir() or d.name in SKIP_DIRS or d.name.startswith("."):
            continue
        if any(d.rglob("*.py")):
            mods.setdefault(d.name, str(d.relative_to(REPO)) + "/")
    return mods


MODULES: dict[str, str] = {}


def module_key(name: str | None, level: int = 0) -> str | None:
    if not name:
        return None
    parts = name.split(".")
    if parts[0] == "controller" and len(parts) > 1:
        parts = parts[1:]
    head = parts[0]
    return head if head in MODULES else None


# ---------------------------------------------------------------------------
# AST helpers
# ---------------------------------------------------------------------------

FuncNode = (ast.FunctionDef, ast.AsyncFunctionDef)
ScopeNode = (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)


def walk_shallow(node: ast.AST):
    """Yield descendants of ``node`` without entering nested def/class bodies."""
    stack = list(ast.iter_child_nodes(node))
    while stack:
        n = stack.pop(0)
        yield n
        if isinstance(n, ScopeNode):
            continue
        stack[0:0] = list(ast.iter_child_nodes(n))


def import_bindings(stmts) -> dict[str, str]:
    out: dict[str, str] = {}
    for n in stmts:
        if isinstance(n, ast.Import):
            for a in n.names:
                k = module_key(a.name)
                if k:
                    out[(a.asname or a.name).split(".")[0]] = k
        elif isinstance(n, ast.ImportFrom):
            if n.level and not n.module:
                for a in n.names:
                    k = module_key(a.name)
                    if k:
                        out[a.asname or a.name] = k
                continue
            k = module_key(n.module)
            if k is None and n.module and n.module.split(".")[0] == "controller":
                for a in n.names:
                    kk = module_key(a.name)
                    if kk:
                        out[a.asname or a.name] = kk
                continue
            if k:
                for a in n.names:
                    out[a.asname or a.name] = k
    return out


def loaded_names(node: ast.AST) -> list[str]:
    """Free-ish names loaded anywhere in node, in source order, de-duplicated."""
    seen: dict[str, None] = {}
    for n in ast.walk(node):
        if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load):
            seen.setdefault(n.id, None)
    # ast.walk is BFS; order by position for determinism of "first referenced".
    pos: dict[str, tuple[int, int]] = {}
    for n in ast.walk(node):
        if isinstance(n, ast.Name) and isinstance(n.ctx, ast.Load):
            p = (n.lineno, n.col_offset)
            if n.id not in pos or p < pos[n.id]:
                pos[n.id] = p
    return sorted(seen, key=lambda k: pos[k])


def local_names(fn: ast.AST) -> set[str]:
    out: set[str] = set()
    if isinstance(fn, FuncNode + (ast.Lambda,)):
        a = fn.args
        for arg in a.posonlyargs + a.args + a.kwonlyargs:
            out.add(arg.arg)
        if a.vararg:
            out.add(a.vararg.arg)
        if a.kwarg:
            out.add(a.kwarg.arg)
    for n in walk_shallow(fn):
        if isinstance(n, ast.Name) and isinstance(n.ctx, (ast.Store, ast.Del)):
            out.add(n.id)
        elif isinstance(n, ast.ExceptHandler) and n.name:
            out.add(n.name)
        elif isinstance(n, FuncNode + (ast.ClassDef,)):
            out.add(n.name)
    return out


def const_str(node, consts: dict[str, str]) -> str | None:
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Name) and node.id in consts:
        return consts[node.id]
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        a, b = const_str(node.left, consts), const_str(node.right, consts)
        if a is not None and b is not None:
            return a + b
    if isinstance(node, ast.JoinedStr):
        parts = []
        for v in node.values:
            if isinstance(v, ast.Constant):
                parts.append(str(v.value))
            elif isinstance(v, ast.FormattedValue):
                s = const_str(v.value, consts)
                if s is None:
                    return None
                parts.append(s)
        return "".join(parts)
    return None


def call_root_name(node) -> str | None:
    while isinstance(node, (ast.Await,)):
        node = node.value
    if isinstance(node, ast.Call):
        node = node.func
    while isinstance(node, ast.Attribute):
        node = node.value
    if isinstance(node, ast.Call):
        return call_root_name(node)
    return node.id if isinstance(node, ast.Name) else None


# ---------------------------------------------------------------------------
# Scope model and reach resolution
# ---------------------------------------------------------------------------

class Scope:
    """A resolution scope: module top level, or a factory function body."""

    def __init__(self, node: ast.AST, parent: "Scope | None", file_module: str | None):
        self.node = node
        self.parent = parent
        self.file_module = file_module
        body = node.body if hasattr(node, "body") else []
        stmts = list(walk_shallow(node)) if parent is not None else list(_module_level_nodes(node))
        self.imports = import_bindings(stmts)
        self.defs: dict[str, ast.AST] = {}
        self.assigns: dict[str, list[ast.AST]] = defaultdict(list)
        self.params: dict[str, tuple[str, ...]] = {}
        self.consts: dict[str, str] = {}
        for n in stmts:
            if isinstance(n, FuncNode + (ast.ClassDef,)):
                self.defs.setdefault(n.name, n)
            elif isinstance(n, ast.Assign):
                for t in n.targets:
                    for nm in _target_names(t):
                        self.assigns[nm].append(n.value)
                if len(n.targets) == 1 and isinstance(n.targets[0], ast.Name):
                    s = const_str(n.value, {})
                    if s is not None:
                        self.consts[n.targets[0].id] = s
            elif isinstance(n, ast.AnnAssign) and n.value is not None:
                for nm in _target_names(n.target):
                    self.assigns[nm].append(n.value)
                if isinstance(n.target, ast.Name):
                    s = const_str(n.value, {})
                    if s is not None:
                        self.consts[n.target.id] = s
        del body

    def all_consts(self) -> dict[str, str]:
        c = dict(self.parent.all_consts()) if self.parent else {}
        c.update(self.consts)
        return c


def _module_level_nodes(mod: ast.Module):
    yield from walk_shallow(mod)


def _target_names(t) -> list[str]:
    if isinstance(t, ast.Name):
        return [t.id]
    if isinstance(t, (ast.Tuple, ast.List)):
        out = []
        for e in t.elts:
            out += _target_names(e)
        return out
    if isinstance(t, ast.Starred):
        return _target_names(t.value)
    return []


class Resolver:
    def __init__(self):
        self.memo: dict[int, tuple[str, ...]] = {}
        self.keep_alive: list[ast.AST] = []

    def reach(self, fn: ast.AST, scope: Scope, stack: frozenset = frozenset()) -> tuple[str, ...]:
        """Ordered controller modules reached by function/class ``fn``."""
        key = id(fn)
        if key in self.memo:
            return self.memo[key]
        if key in stack:
            return ()
        stack = stack | {key}
        out: dict[str, None] = {}
        # Imports inside fn (any depth).
        inner_imports = import_bindings(ast.walk(fn))
        locals_ = local_names(fn)
        # Annotations of fn's own params (pydantic body models etc.) are names too.
        for nm in loaded_names(fn):
            if nm in inner_imports:
                out.setdefault(inner_imports[nm], None)
                continue
            if nm in locals_:
                continue
            for m in self.resolve_name(nm, scope, stack):
                out.setdefault(m, None)
        res = tuple(out)
        self.memo[key] = res
        return res

    def resolve_name(self, nm: str, scope: Scope | None, stack: frozenset) -> tuple[str, ...]:
        while scope is not None:
            if scope.parent is not None and scope.file_module == "api" and nm in NAME_REACH_OVERRIDES \
                    and nm in scope.assigns:
                return NAME_REACH_OVERRIDES[nm]
            if nm in scope.params:
                return scope.params[nm]
            if nm in scope.imports:
                return (scope.imports[nm],)
            if nm in scope.defs:
                return self.reach(scope.defs[nm], scope, stack)
            if nm in scope.assigns:
                return self.reach_assign(nm, scope, stack)
            scope = scope.parent
        return ()

    def reach_assign(self, nm: str, scope: Scope, stack: frozenset) -> tuple[str, ...]:
        key = ("assign", id(scope), nm)
        if key in stack:
            return ()
        stack = stack | {key}
        out: dict[str, None] = {}
        for value in scope.assigns[nm]:
            for n2 in loaded_names(value):
                if n2 == nm:
                    continue
                for m in self.resolve_name(n2, scope, stack):
                    out.setdefault(m, None)
        return tuple(out)


# ---------------------------------------------------------------------------
# main.py: build_app argument -> constructing module
# ---------------------------------------------------------------------------

def main_py_param_modules(build_app: ast.FunctionDef) -> dict[str, tuple[str, ...]]:
    tree = ast.parse((CONTROLLER / "main.py").read_text())
    imports = import_bindings(ast.walk(tree))
    assigns: dict[str, list[ast.AST]] = defaultdict(list)
    for n in ast.walk(tree):
        if isinstance(n, ast.Assign):
            for t in n.targets:
                for nm in _target_names(t):
                    assigns[nm].append(n.value)
        elif isinstance(n, ast.AnnAssign) and n.value is not None:
            for nm in _target_names(n.target):
                assigns[nm].append(n.value)
    for vals in assigns.values():
        vals.sort(key=lambda v: (v.lineno, v.col_offset))

    def var_modules(nm: str, depth: int = 0) -> tuple[str, ...]:
        if nm in imports:
            return (imports[nm],)
        if depth > 3:
            return ()
        for v in assigns.get(nm, []):
            root = call_root_name(v)
            if root and root in imports:
                return (imports[root],)
        for v in assigns.get(nm, []):
            found: dict[str, None] = {}
            for n2 in loaded_names(v):
                if n2 in imports:
                    found.setdefault(imports[n2], None)
            if found:
                return tuple(found)
        return ()

    params = [a.arg for a in build_app.args.args]
    out: dict[str, tuple[str, ...]] = {}
    for call in ast.walk(tree):
        if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Name) and call.func.id == "build_app"):
            continue
        for i, arg in enumerate(call.args):
            if i < len(params) and isinstance(arg, ast.Name):
                out.setdefault(params[i], var_modules(arg.id))
        for kw in call.keywords:
            if kw.arg and isinstance(kw.value, ast.Name):
                out.setdefault(kw.arg, var_modules(kw.value.id))
    return out


def annotation_modules(ann, scope: Scope) -> tuple[str, ...]:
    if ann is None:
        return ()
    out: dict[str, None] = {}
    for nm in loaded_names(ann):
        r = scope.imports.get(nm)
        if r:
            out.setdefault(r, None)
    if isinstance(ann, ast.Constant) and isinstance(ann.value, str):
        for nm in re.findall(r"[A-Za-z_]\w*", ann.value):
            r = scope.imports.get(nm)
            if r:
                out.setdefault(r, None)
    return tuple(out)


# ---------------------------------------------------------------------------
# Route extraction
# ---------------------------------------------------------------------------

def normalize_path(p: str) -> str:
    return re.sub(r"\{([^}:]+):[^}]+\}", r"{\1}", p)


def router_prefix(scope: Scope, recv: str) -> str | None:
    """Prefix of APIRouter bound to ``recv`` in scope chain; None if not a router."""
    s = scope
    while s is not None:
        for v in s.assigns.get(recv, []):
            if isinstance(v, ast.Call) and call_root_name(v) == "APIRouter":
                for kw in v.keywords:
                    if kw.arg == "prefix":
                        return const_str(kw.value, s.all_consts()) or ""
                return ""
            if isinstance(v, ast.Call) and call_root_name(v) in ("FastAPI",):
                return ""
        if recv in s.params:
            return ""
        s = s.parent
    return None


def extract_routes(path: Path, resolver: Resolver, build_app_params: dict[str, tuple[str, ...]]):
    rel = str(path.relative_to(REPO))
    src = path.read_text()
    tree = ast.parse(src)
    resolver.keep_alive.append(tree)  # memo keys are id(node); ids must stay unique
    file_mod = path.stem if path.parent == CONTROLLER else module_key(path.parent.name)
    mod_scope = Scope(tree, None, file_mod)
    routes = []

    def visit(node, scope: Scope, factory: ast.AST | None):
        for child in ast.iter_child_nodes(node):
            if isinstance(child, FuncNode):
                handled = False
                for dec in child.decorator_list:
                    r = route_from_decorator(dec, scope)
                    if r is None:
                        continue
                    handled = True
                    methods, rpath, in_schema = r
                    mods = list(resolver.reach(child, scope))
                    if file_mod and file_mod not in ("api",) and file_mod not in mods:
                        mods.insert(0, file_mod)
                    for m in methods:
                        routes.append({
                            "method": m, "path": normalize_path(rpath), "raw_path": rpath,
                            "handler": child.name, "file": rel, "line": child.lineno,
                            "modules": [x for x in mods if x not in ("api", "main")],
                            "in_schema": in_schema,
                        })
                if not handled:
                    # Factory functions (build_app, build_router, add_*_route) open a scope.
                    sub = Scope(child, scope, file_mod)
                    if child.name == "build_app" and file_mod == "api":
                        for a in child.args.args + child.args.kwonlyargs:
                            ann = annotation_modules(a.annotation, scope)
                            sub.params[a.arg] = ann or build_app_params.get(a.arg, ()) or PARAM_MODULE_OVERRIDES.get(a.arg, ())
                    else:
                        for a in child.args.args + child.args.kwonlyargs:
                            sub.params[a.arg] = annotation_modules(a.annotation, scope)
                    visit(child, sub, child)
            elif isinstance(child, ast.ClassDef):
                continue
            else:
                visit(child, scope, factory)

    def route_from_decorator(dec, scope: Scope):
        if not (isinstance(dec, ast.Call) and isinstance(dec.func, ast.Attribute)):
            return None
        verb = dec.func.attr
        if verb not in ROUTE_VERBS or not isinstance(dec.func.value, ast.Name):
            return None
        recv = dec.func.value.id
        prefix = "" if recv == "app" else router_prefix(scope, recv)
        if prefix is None:
            return None
        if not dec.args:
            return None
        p = const_str(dec.args[0], scope.all_consts())
        if p is None:
            return None
        in_schema = True
        methods: list[str] = []
        for kw in dec.keywords:
            if kw.arg == "include_in_schema" and isinstance(kw.value, ast.Constant):
                in_schema = bool(kw.value.value)
            if kw.arg == "methods" and isinstance(kw.value, (ast.List, ast.Tuple)):
                methods = [str(e.value).lower() for e in kw.value.elts if isinstance(e, ast.Constant)]
        if verb == "websocket":
            methods, in_schema = ["websocket"], False
        elif verb != "api_route":
            methods = [verb]
        return methods, prefix + p, in_schema

    visit(tree, mod_scope, None)

    # Data-driven routes: workflow_host.CANONICAL_API_ROUTES mounted with DEFAULT_API_PREFIX.
    if path.name == "workflow_host.py":
        prefix = mod_scope.consts.get("DEFAULT_API_PREFIX", "/api/v1")
        for n in ast.walk(tree):
            if isinstance(n, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "CANONICAL_API_ROUTES" for t in n.targets):
                pass
            elif isinstance(n, ast.AnnAssign) and isinstance(n.target, ast.Name) and n.target.id == "CANONICAL_API_ROUTES":
                pass
            else:
                continue
            for c in ast.walk(n.value):
                if isinstance(c, ast.Call) and call_root_name(c) == "RouteTemplate" and len(c.args) >= 3:
                    m, p, name = (const_str(a, {}) for a in c.args[:3])
                    routes.append({
                        "method": m.lower(), "path": normalize_path(prefix + p), "raw_path": prefix + p,
                        "handler": f"OzmaWorkflowHost.mount:{name}", "file": rel, "line": c.lineno,
                        "modules": ["workflow_host"], "in_schema": True,
                    })
    return routes


# ---------------------------------------------------------------------------
# Ownership
# ---------------------------------------------------------------------------

def path_prefix(p: str) -> str:
    segs = [s for s in p.split("/") if s]
    if len(segs) >= 3 and segs[0] == "api" and segs[1] == "v1":
        return segs[2]
    return segs[0] if segs else ""


def capability_of(mod: str, path: str | None = None) -> str:
    """Owner of a module; for split modules the owner of the part serving ``path``."""
    if path is not None and cm.is_split(mod):
        return cm.route_capability(mod, path)
    return cm.capability_of(mod)


def operation_owner(op: dict, path: str) -> tuple[str, str, list[str]]:
    caps = []
    for m in op["modules"]:
        c = capability_of(m, path)
        if c != CORE and c not in caps:
            caps.append(c)
    for rx, owner, why in PATH_OWNER_OVERRIDES:
        if re.search(rx, path):
            return owner, f"override: {why}", caps
    defining = Path(op["file"]).stem
    if defining != "api" and defining in cm.MODULE_TABLE:
        if cm.is_split(defining):
            return capability_of(defining, path), f"split module {defining}", caps
        return capability_of(defining), f"defining module {defining}", caps
    pref = PREFIX_OWNER.get(path_prefix(path))
    if len(caps) == 1:
        return caps[0], "single capability reached", caps
    if len(caps) > 1:
        if pref in caps:
            return pref, "prefix among reached capabilities", caps
        return caps[0], "first-referenced capability", caps
    if pref is not None:
        return pref, "prefix (only core modules reached)", caps
    return CORE, "only core modules reached", caps


def build() -> tuple[dict, str]:
    MODULES.clear()
    MODULES.update(discover_modules())
    problems = cm.validate(MODULES)
    bad_prefix = sorted(k for k, c in PREFIX_OWNER.items() if c not in ALL_OWNERS)
    if problems or bad_prefix:
        raise SystemExit(f"module table mismatch: {problems} bad_prefix={bad_prefix}")

    api_tree = ast.parse((CONTROLLER / "api.py").read_text())
    build_app = next(n for n in api_tree.body if isinstance(n, ast.FunctionDef) and n.name == "build_app")
    bap = main_py_param_modules(build_app)

    resolver = Resolver()
    routes = []
    files = sorted(CONTROLLER.glob("*.py"))
    for d in sorted(CONTROLLER.iterdir()):
        if d.is_dir() and d.name not in SKIP_DIRS and not d.name.startswith("."):
            files += sorted(d.rglob("*.py"))
    for f in files:
        if "__pycache__" in f.parts:
            continue
        src = f.read_text()
        if "APIRouter" not in src and "@app." not in src and f.name != "workflow_host.py":
            continue
        routes += extract_routes(f, resolver, bap)
    routes.sort(key=lambda r: (r["path"], r["method"], r["file"], r["line"]))

    http = {"get", "post", "put", "patch", "delete", "head", "options", "trace"}
    pinned = json.loads(OPENAPI.read_text())["paths"]
    if not OPENAPI_WORKING.exists():
        raise SystemExit(f"{OPENAPI_WORKING.relative_to(REPO)} missing; run "
                         "tools/controller_migration/openapi_working_tree.py first")
    working = json.loads(OPENAPI_WORKING.read_text())["paths"]
    union = sorted(set(pinned) | set(working))

    by_key: dict[tuple[str, str], list[dict]] = defaultdict(list)
    for r in routes:
        by_key[(r["path"], r["method"])].append(r)

    paths_out: dict[str, dict] = {}
    no_handler: list[dict] = []
    for p in union:
        methods = sorted({m for m in pinned.get(p, {}) if m in http}
                         | {m for m in working.get(p, {}) if m in http})
        ops = []
        for m in methods:
            cands = by_key.get((p, m), [])
            if not cands:
                no_handler.append({"path": p, "method": m})
                continue
            r = cands[0]  # FastAPI dispatches to the first registered match
            owner, basis, caps = operation_owner(r, p)
            ops.append({
                "method": m, "handler": r["handler"], "file": r["file"], "line": r["line"],
                "location": f'{r["file"]}:{r["line"]}', "modules": r["modules"],
                "capabilities_reached": caps, "owner": owner, "owner_basis": basis,
                "shadowed_duplicates": [f'{c["file"]}:{c["line"]}' for c in cands[1:]],
            })
        pref = PREFIX_OWNER.get(path_prefix(p))
        owners = sorted({o["owner"] for o in ops})
        if not ops:
            owner, basis = (pref or CORE), "no handler found; prefix"
        elif len(owners) == 1:
            owner, basis = owners[0], ops[0]["owner_basis"]
        else:
            owner = pref if pref in owners else ops[0]["owner"]
            basis = "operations disagree; prefix" if pref in owners else "operations disagree; first operation"
        caps_all: list[str] = []
        mods_all: list[str] = []
        for o in ops:
            for c in o["capabilities_reached"]:
                if c not in caps_all:
                    caps_all.append(c)
            for m in o["modules"]:
                if m not in mods_all:
                    mods_all.append(m)
        entry = {
            "spec": "pinned" if p in pinned else "working-tree-only",
            "in_working_tree": p in working,
            "methods": methods,
            "handler": ", ".join(sorted({o["handler"] for o in ops})) or None,
            "location": ", ".join(sorted({o["location"] for o in ops})) or None,
            "modules": mods_all,
            "owner": owner,
            "owner_basis": basis,
            "operations": ops,
        }
        if len(caps_all) > 1:
            entry["multi_owner"] = sorted(caps_all)
        others = sorted(c for c in caps_all if c != owner)
        if others:
            kinds, note = {}, GENERIC_NOTE
            for rx, ks, n in RESOLUTION_NOTES:
                if re.search(rx, p):
                    kinds, note = ks, n
                    break
            entry["resolution"] = {
                "owner": owner,
                "rpc_to": {c: sorted({m for m in mods_all if capability_of(m, p) == c}) for c in others},
                "kinds": {c: kinds.get(c, "rpc") for c in others},
                "note": note,
            }
        paths_out[p] = entry

    oa_keys = ({(p, m) for p in pinned for m in pinned[p] if m in http}
               | {(p, m) for p in working for m in working[p] if m in http})
    not_in_oa = []
    seen = set()
    for r in routes:
        k = (r["path"], r["method"])
        if k in oa_keys or k in seen:
            continue
        seen.add(k)
        owner, basis, caps = operation_owner(r, r["path"])
        kind = ("websocket" if r["method"] == "websocket" else
                "include_in_schema=False" if not r["in_schema"] else "not in either OpenAPI")
        not_in_oa.append({"path": r["path"], "method": r["method"], "handler": r["handler"],
                          "location": f'{r["file"]}:{r["line"]}', "kind": kind, "owner": owner,
                          "calls_into": sorted(c for c in caps if c != owner)})

    mod_out = {m: {"capability": cm.capability_of(m), "path": MODULES[m],
                   **({"split": True} if cm.is_split(m) else {})} for m in sorted(MODULES)}
    owned_one = sum(1 for v in paths_out.values() if v["owner"] in ALL_OWNERS)
    core_rpc = sorted(p for p, v in paths_out.items() if v["owner"] == CORE and "resolution" in v
                      and "rpc" in v["resolution"]["kinds"].values())
    gate_pass = owned_one == len(union) and not no_handler and not core_rpc
    result = {
        "generator": "tools/controller_migration/ownership_map.py",
        "inventory": cm.inventory(),
        "openapi": {
            "pinned_file": str(OPENAPI.relative_to(REPO)),
            "working_tree_file": str(OPENAPI_WORKING.relative_to(REPO)),
            "pinned_paths": len(pinned),
            "working_tree_paths": len(working),
            "union_paths": len(union),
            "working_tree_only_paths": sum(1 for p in union if p not in pinned),
            "pinned_not_in_working_tree": sum(1 for p in pinned if p not in working),
            "union_operations": len(oa_keys),
        },
        "capabilities": list(ALL_OWNERS),
        "summary": {
            "gate_pass": gate_pass,
            "paths_with_one_owner": owned_one,
            "paths_per_owner": {c: sum(1 for v in paths_out.values() if v["owner"] == c) for c in ALL_OWNERS},
            "core_owned_paths_with_rpc_to_capability": core_rpc,
            "multi_owner_paths": sum(1 for v in paths_out.values() if "multi_owner" in v),
            "openapi_operations_without_handler": len(no_handler),
            "handlers_not_in_openapi": len(not_in_oa),
            "build_app_param_modules": {k: list(v) for k, v in sorted(
                {a.arg: (annotation_modules(a.annotation, Scope(api_tree, None, "api"))
                         or bap.get(a.arg, ()) or PARAM_MODULE_OVERRIDES.get(a.arg, ()))
                 for a in build_app.args.args + build_app.args.kwonlyargs}.items())},
        },
        "modules": mod_out,
        "paths": paths_out,
        "openapi_without_handler": no_handler,
        "handlers_not_in_openapi": not_in_oa,
    }
    return result, render_md(result)


# ---------------------------------------------------------------------------
# Markdown
# ---------------------------------------------------------------------------

def render_md(res: dict) -> str:
    paths = res["paths"]
    route_counts = Counter(v["owner"] for v in paths.values())
    mod_counts = Counter(v["capability"] for v in res["modules"].values())
    multi = {p: v for p, v in paths.items() if "multi_owner" in v}
    gate_ok = res["summary"]["gate_pass"]
    oa = res["openapi"]
    inv = res["inventory"]
    L = []
    L.append("# Controller ownership map (A1)")
    L.append("")
    L.append("Generated by `tools/controller_migration/ownership_map.py` from the union of "
             "`docs/openapi-controller.json` (pinned) and `docs/controller-migration/openapi-working-tree.json` "
             "(working tree) and a static `ast` scan of `controller/`. Module owners come from the shared "
             "table in `tools/controller_migration/capability_map.py`. Do not edit by hand; edit the "
             "tables and re-run. Full per-path data: `ownership-map.json`.")
    L.append("")
    L.append(f"Inventory: ozma HEAD `{inv['ozma_head']}`, controller inventory SHA-256 "
             f"`{inv['controller_inventory_sha256']}` ({inv['controller_files']} files), pinned OpenAPI "
             f"`{inv['openapi_pinned_sha256']}`, working-tree OpenAPI `{inv['openapi_working_tree_sha256']}`.")
    L.append("")
    L.append("## Gate")
    L.append("")
    L.append(f"- OpenAPI union: {oa['union_paths']} paths ({oa['union_operations']} operations): "
             f"{oa['pinned_paths']} pinned, {oa['working_tree_only_paths']} working-tree-only; "
             f"{oa['pinned_not_in_working_tree']} pinned paths are absent from the working tree.")
    L.append(f"- Paths with exactly one owner: {res['summary']['paths_with_one_owner']}. "
             f"Core-owned paths needing rpc to a capability: "
             f"{len(res['summary']['core_owned_paths_with_rpc_to_capability'])}. "
             f"Gate: **{'PASS' if gate_ok else 'FAIL'}**.")
    L.append(f"- Paths whose handlers reach more than one non-core capability: {len(multi)}, "
             "each with a resolution below.")
    L.append(f"- OpenAPI operations with no handler found: {res['summary']['openapi_operations_without_handler']}.")
    L.append(f"- Registered handlers in neither OpenAPI document: {res['summary']['handlers_not_in_openapi']}.")
    L.append("")
    L.append("## Counts per capability")
    L.append("")
    wt_counts = Counter(v["owner"] for v in paths.values() if v["spec"] == "working-tree-only")
    L.append("| Capability | Union paths owned | of which working-tree-only | Modules |")
    L.append("|---|---:|---:|---:|")
    for c in res["capabilities"]:
        L.append(f"| {c} | {route_counts.get(c, 0)} | {wt_counts.get(c, 0)} | {mod_counts.get(c, 0)} |")
    L.append(f"| **total** | {sum(route_counts.values())} | {sum(wt_counts.values())} | {sum(mod_counts.values())} |")
    L.append("")
    L.append("## Working-tree-only paths")
    L.append("")
    L.append("Paths in `openapi-working-tree.json` but not in the pinned document (likely uncommitted work).")
    L.append("")
    L.append("| Owner | Prefix | Paths | Examples |")
    L.append("|---|---|---:|---|")
    wt_groups: dict[tuple[str, str], list[str]] = defaultdict(list)
    for p, v in paths.items():
        if v["spec"] == "working-tree-only":
            wt_groups[(v["owner"], path_prefix(p))].append(p)
    for (o, pre), ps in sorted(wt_groups.items()):
        L.append(f"| {o} | {pre} | {len(ps)} | " + ", ".join(f"`{x}`" for x in ps[:3]) + " |")
    gone = [p for p, v in paths.items() if not v["in_working_tree"]]
    L.append("")
    L.append(f"Pinned paths absent from the working tree: {len(gone)}"
             + (": " + ", ".join(f"`{x}`" for x in gone) if gone else "") + ".")
    L.append("")
    L.append("## OpenAPI paths with no handler found")
    L.append("")
    if res["openapi_without_handler"]:
        for e in res["openapi_without_handler"]:
            L.append(f"- `{e['method'].upper()} {e['path']}` (owner by prefix: {paths[e['path']]['owner']})")
    else:
        L.append("None. Every OpenAPI operation resolved to a registered handler.")
    L.append("")
    L.append("## Handlers not in OpenAPI")
    L.append("")
    kinds = Counter(e["kind"] for e in res["handlers_not_in_openapi"])
    L.append(", ".join(f"{k}: {v}" for k, v in sorted(kinds.items())) or "None.")
    L.append("")
    by_prefix: dict[tuple[str, str, str], list[dict]] = defaultdict(list)
    for e in res["handlers_not_in_openapi"]:
        pre = path_prefix(e["path"]) if e["path"].startswith("/api/v1/") else "(non-/api/v1)"
        by_prefix[(e["kind"], e["owner"], pre)].append(e)
    L.append("| Kind | Owner | Prefix | Count | Examples |")
    L.append("|---|---|---|---:|---|")
    for (k, o, pre), es in sorted(by_prefix.items()):
        ex = ", ".join(f"`{e['method'].upper()} {e['path']}`" for e in es[:3])
        L.append(f"| {k} | {o} | {pre} | {len(es)} | {ex} |")
    L.append("")
    L.append("## Multi-owner paths and resolutions")
    L.append("")
    L.append("The owner keeps the route. Calls into modules of the other capabilities "
             "listed become core-routed `rpc` calls (or event subscriptions) to that "
             "capability, declared in the owner's manifest `requires`.")
    L.append("")
    L.append("| Path | Spec | Handler | Capabilities reached | Owner | Calls into (kind) | Resolution |")
    L.append("|---|---|---|---|---|---|---|")
    for p, v in multi.items():
        rpc = "; ".join(f"{c} ({', '.join(ms)}) [{v['resolution']['kinds'][c]}]"
                        for c, ms in v["resolution"]["rpc_to"].items())
        L.append(f"| `{p}` | {v['spec']} | `{v['handler']}` | {', '.join(v['multi_owner'])} | **{v['owner']}** | {rpc} "
                 f"| {v['resolution']['note']} |")
    L.append("")
    single = {p: v for p, v in paths.items() if "resolution" in v and "multi_owner" not in v}
    L.append("## Other cross-capability paths")
    L.append("")
    L.append("These reach one non-core capability but are owned by another capability "
             "(or by core) through an override. They need the same RPC treatment.")
    L.append("")
    L.append("| Path | Spec | Owner | Calls into (kind) | Resolution |")
    L.append("|---|---|---|---|---|")
    for p, v in single.items():
        rpc = "; ".join(f"{c} ({', '.join(ms)}) [{v['resolution']['kinds'][c]}]"
                        for c, ms in v["resolution"]["rpc_to"].items())
        L.append(f"| `{p}` | {v['spec']} | **{v['owner']}** | {rpc} | {v['resolution']['note']} |")
    L.append("")
    # Cross-capability RPC demand, aggregated.
    edges = Counter()
    for v in list(multi.values()) + list(single.values()):
        for c in v["resolution"]["rpc_to"]:
            if v["resolution"]["kinds"][c] == "rpc":
                edges[(v["owner"], c)] += 1
    L.append("### Aggregated RPC edges from cross-capability paths")
    L.append("")
    L.append("Only `rpc` kinds; `event`, `hook`, `aggregator` and `contract` create no owner -> callee "
             "dependency.")
    L.append("")
    L.append("| Owner (caller) | Callee capability | Paths |")
    L.append("|---|---|---:|")
    for (a, b), n in sorted(edges.items(), key=lambda kv: (-kv[1], kv[0])):
        L.append(f"| {a} | {b} | {n} |")
    L.append("")
    # Prefix mismatches: owner differs from the prefix table.
    mism = [(p, v) for p, v in paths.items()
            if PREFIX_OWNER.get(path_prefix(p)) not in (None, v["owner"])]
    L.append("## Paths whose owner differs from their URL prefix")
    L.append("")
    L.append("These need per-route entries (not a prefix) in the owner's manifest.")
    L.append("")
    L.append("| Path | Prefix capability | Owner | Basis |")
    L.append("|---|---|---|---|")
    for p, v in mism:
        L.append(f"| `{p}` | {PREFIX_OWNER.get(path_prefix(p))} | {v['owner']} | {v['owner_basis']} |")
    L.append("")
    L.append("## Module table decisions")
    L.append("")
    L.append("The module table, the A1/A2 decisions and the split rules live in "
             "`tools/controller_migration/capability_map.py`; the summary is `capability-map.md`.")
    L.append("")
    L.append("## Module → capability")
    L.append("")
    by_cap: dict[str, list[str]] = defaultdict(list)
    for m, v in res["modules"].items():
        by_cap[v["capability"]].append(m)
    for c in res["capabilities"]:
        L.append(f"- **{c}** ({len(by_cap.get(c, []))}): " + ", ".join(
            f"`{m}`" + (" (split)" if res["modules"][m].get("split") else "") for m in sorted(by_cap.get(c, []))))
    L.append("")
    return "\n".join(L)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--check", action="store_true", help="exit 1 if outputs are stale")
    args = ap.parse_args()
    res, md = build()
    js = json.dumps(res, indent=2, sort_keys=False) + "\n"
    if args.check:
        ok = OUT_JSON.exists() and OUT_JSON.read_text() == js and OUT_MD.exists() and OUT_MD.read_text() == md
        print("up to date" if ok else "stale")
        return 0 if ok else 1
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    OUT_JSON.write_text(js)
    OUT_MD.write_text(md)
    s = res["summary"]
    o = res["openapi"]
    print(f"union_paths={o['union_paths']} pinned={o['pinned_paths']} working_tree_only={o['working_tree_only_paths']} "
          f"owned={s['paths_with_one_owner']} multi_owner={s['multi_owner_paths']} "
          f"no_handler={s['openapi_operations_without_handler']} not_in_openapi={s['handlers_not_in_openapi']} "
          f"core_rpc={len(s['core_owned_paths_with_rpc_to_capability'])} gate={'pass' if s['gate_pass'] else 'fail'}")
    return 0 if s["gate_pass"] else 1


if __name__ == "__main__":
    sys.exit(main())
