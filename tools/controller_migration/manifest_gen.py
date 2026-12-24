#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Generate controller capability manifests and contracts from the A3 inventory.

Node K-x of docs/controller-capability-migration-plan.md. For one capability
(or all of them) this writes, under capabilities/<cap>/:

  manifest.json         {"schema", "manifest"} for org.ozma.controller-capability/1,
                        unsigned (signatures are added at build/release time)
  contract.md           RPC operations, HTTP routes and events the capability
                        provides, and what it requires from core and others
  contract.schema.json  JSON Schemas for its HTTP bodies, RPC payloads and events

For the core (``--cap core``), which is not a capability, it writes
capabilities/core/core.json (the A4 ``core`` object a capability set is checked
against) instead of manifest.json.

Inputs, all read-only:
  docs/controller-migration/{ownership-map,capability-map,callback-graph}.json
  docs/controller-migration/openapi-working-tree.json
  controller/**/*.py (AST only, plus the pure scope function of the auth
  middleware, which is executed in an empty namespace)
  capabilities/<cap>/overrides.json (optional, handwritten, merged last)

The contract is A4.7 (SDK commit 2586ada, revision 7 of
org.ozma.controller-capability/1, ABI 1.4): route path templates (with the
root, trailing slashes and HTTP and WebSocket routes on one template), auth
none routes, route principals and client certificates, WebSocket message
limits, the scope hierarchy, one dotted naming grammar, wildcard
subscriptions, per-method requires, network and host-provider leases, lease
overlap, streamed rpc, the A6 crypto suite and the ABI 1.2 manifest fields:
route `credential` (a token the handler verifies itself), route `forward`
(edge-forward response policy) and egress ranges in network leases, and the
ABI 1.3 features: route `forward.pass_typed` (typed node errors) and fault
`code`s beside `Err`, and the ABI 1.4 route field `browser_session:
"optional"` (an optional browser session on a safe-method `auth: none` http
route, listed in local policy `browser_session_optional`). A manifest
declares contract minor 4 when a route uses `browser_session`, minor 3 when
it uses `pass_typed` or provides a method whose fault list names a code,
minor 2 when it uses an ABI 1.2 field, minor 1 when it uses an ABI 1.1
feature, 1.0 otherwise.

Standard library only. Output is deterministic; capabilities/index.json
records the A3 inventory hash, the input digests and the output digests.

Usage:
  manifest_gen.py --cap grid            generate one capability
  manifest_gen.py --cap core --cap grid generate several
  manifest_gen.py --all                 generate every A3 capability and core
  manifest_gen.py --check [--cap X|--all]
                                        exit 1 if outputs are stale, the A3
                                        inventory hash changed, or the live
                                        controller tree no longer matches A3
  manifest_gen.py --report [--all]      print per-capability issues, write nothing
  manifest_gen.py --out DIR ...         write to DIR instead of capabilities/
  manifest_gen.py --verify [--sdk PATH] [--cap X|--all]
                                        gate: sign a temporary copy of each
                                        manifest with the A4 test-vector key in
                                        /tmp, run the A4 checker (needs the
                                        SDK worktree, jsonschema, cryptography).
                                        With --cap, the set is X plus its
                                        closure (transitive providers and
                                        exact-subscription publishers); exit 3
                                        when the closure cannot be completed
  manifest_gen.py --all --out DIR --blockers FILE
                                        also write the remaining blockers per
                                        capability (Markdown) to FILE
"""
from __future__ import annotations

import argparse
import ast
import copy
import hashlib
import json
import re
import sys
import textwrap
from collections import defaultdict
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
CONTROLLER = REPO / "controller"
A3_DIR = REPO / "docs" / "controller-migration"
A3_FILES = {
    "ownership": A3_DIR / "ownership-map.json",
    "capability_map": A3_DIR / "capability-map.json",
    "callback_graph": A3_DIR / "callback-graph.json",
    "openapi_working_tree": A3_DIR / "openapi-working-tree.json",
}
CAPS_DIR = REPO / "capabilities"
DEFAULT_SDK = REPO.parent / "ozma-wt" / "sdk-a48"
SELF = Path(__file__).resolve()

SCHEMA = "org.ozma.controller-capability/1"
CONTRACT_PREFIX = "org.ozma.controller"
ABI = {"major": 1, "minor": 0}            # capability contract ABI of a manifest without 1.1 to 1.5 features
ABI_SERVED = {"major": 1, "minor": 5}     # ABI the core serves (A4.8, revision 8: 1.5)
CONTRACT_REVISION = "A4.8, SDK `7b01b98`, revision 8"
# Explicit isolated candidate output for media only (`--media-abi16-candidate`):
# not a default ABI change and not used by any other capability.
CANDIDATE_ABI_SERVED = {"major": 1, "minor": 6}  # candidate core served ABI (A4.9, revision 9)
CANDIDATE_CONTRACT_REVISION = "A4.9, SDK `1a6d8b1`, revision 9"
CORE = "core"
# Capabilities generated only as an inventory draft (manifest.draft.json), whose
# directory is otherwise owned by someone else. Empty since K-media generates
# media's manifest; kept for a future joint capability.
DRAFT_CAPS: dict[str, str] = {}
# Capabilities whose generated files include `inventory.json`, an A3 route
# snapshot in the format the capability's reviewer defined (media Codex,
# org.ozma.controller-migration.media-inventory/1).
INVENTORY_CAPS = {"media": "org.ozma.controller-migration.media-inventory/1"}
# A shared library record (`libraries` in the owner's overrides.json): a build
# dependency that replaces a contract dependency of the A3 table.
LIBRARY_KEYS = {"name", "kind", "consumers", "python_source", "api", "replaces", "must_not_depend_on", "notes"}
# Fixture provenance written beside copied fixtures (<cap>/fixtures/PROVENANCE.json).
FIXTURE_PROVENANCE = "PROVENANCE.json"
LOCAL_POLICY_FILE = "local-policy.json"
VERSION = "0.1.0"
SKIP_PARTS = {"tests", "__pycache__", "node_modules"}   # same as capability_map.SKIP_PARTS

# Patterns from the A4 schemas (controller-capability-v1 at 7b01b98, revision 8).
ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
SEGMENT = r"[a-z0-9][a-z0-9_-]*"
NAME_RE = re.compile(rf"^(?=.{{1,128}}$){SEGMENT}(\.{SEGMENT})+$")          # contract and topic names
SUB_RE = re.compile(rf"^(?=.{{1,128}}$){SEGMENT}(\.{SEGMENT})+(\.\*)?$")   # subscriptions
METHOD_RE = re.compile(rf"^(?=.{{1,128}}$){SEGMENT}(\.{SEGMENT})*$")        # RPC methods
_STATIC = r"[A-Za-z0-9._~-]+"
_PARAM = r"\{[a-z_][a-z0-9_]*\}"
# ABI 1.1: the root template "/" and a template ending in "/" (also after a tail).
PATH_RE = re.compile(rf"^(?=.{{1,512}}$)(/|(/({_STATIC}|{_PARAM}))*/({_STATIC}|{_PARAM}|\{{[a-z_][a-z0-9_]*:path\}})/?)$")
PRINCIPAL_KINDS = ("user", "node")
CLIENT_CERT_MODES = ("optional", "required")
MAX_MESSAGE_BYTES = 16 * 1024 * 1024      # largest route max_message_bytes (ABI 1.1)
HOST_LEASE_KINDS = ("host-network", "host-service")
# Lease kinds whose exclusive leases forbid overlap by default (revision 4, Overlap).
OVERLAP_FORBID_KINDS = ("storage", "device", "port", "host-network", "host-service")
STREAM_MODES = ("optional", "required")
# ABI 1.2 route credential and forward (revision 5), as tools/controller_capability.py.
CREDENTIAL_KIND_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,63}$")
CREDENTIAL_NAME_RE = re.compile(r"^[A-Za-z0-9._~-]{1,64}$")
HOP_BY_HOP = frozenset({"connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding",
                        "upgrade"})
CREDENTIAL_SOURCE_FORBIDDEN = frozenset({"cookie", "proxy-authorization", "x-ozma-client-cert", "host",
                                         "content-length", "content-type"}) | HOP_BY_HOP
FORWARD_HEADER_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,63}$")
FORWARD_HEADERS_DEFAULT = ("content-type", "cache-control", "etag", "last-modified", "content-range",
                           "accept-ranges", "content-disposition")
FORWARD_HEADERS_FORBIDDEN = frozenset({"set-cookie", "www-authenticate", "proxy-authenticate", "content-length",
                                       "authorization", "cookie", "proxy-authorization"}) | HOP_BY_HOP
SAFE_METHODS = {"GET", "HEAD", "OPTIONS"}
# ABI 1.5 forward.content_types entries (revision 8): lowercase type/subtype, no parameters.
MEDIA_TYPE_RE = re.compile(r"^[a-z0-9][a-z0-9!#$&^_.+-]{0,63}/[a-z0-9][a-z0-9!#$&^_.+-]{0,63}\Z")
HTTP_METHODS = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"]
SCOPE_RANK = {"read": 0, "write": 1, "admin": 2}
SCOPE_CONST = {"SCOPE_READ": "read", "SCOPE_WRITE": "write", "SCOPE_ADMIN": "admin"}
SCOPE_GUARDS = {"_require_scope", "require_scope", "has_scope"}
# Custom `_require_*` guards that add a constraint without replacing the
# ordinary JWT/middleware scope: `_require_node_use` is a conditional
# node-owner check, and `_require_legacy_receiver_mode` is an additive 409
# mode constraint. Every other custom guard stays conservative.
ADDITIVE_GUARDS = frozenset({"_require_node_use", "_require_legacy_receiver_mode"})

# Pure functions of the auth middleware in controller/api.py::build_app that
# decide the scope a request needs. They are executed, not reimplemented, so
# the manifest scope cannot drift from the code. The digests pin the reviewed
# source; a change fails --check until this generator is reviewed.
MIDDLEWARE_FUNCS = ("_path_under", "_is_read_post", "_required_scope")
MIDDLEWARE_CONSTS = ("_ADMIN_PREFIXES", "_ADMIN_SELF_PATHS", "_SAFE_METHODS", "_READ_POST_EXACT",
                     "_AUTH_EXEMPT", "_AUTH_EXEMPT_PREFIXES", "_NODE_TOKEN_PATHS")
MIDDLEWARE_SHA256 = {
    "_path_under": "9698fa45ff30acd0389d43f37b85953d5b7baffb8aa7caef67644197cfc4ae33",
    "_is_read_post": "22115bfee3a1def5c831abcea88105f647d646984638ff7a3de6df4f36d10905",
    "_required_scope": "20c5e416213a4fa1d0bca21f52a5e31c941890f7e9ca61474649cb73f3093c0f",
}


# Contract revision batches recorded in core/overrides.json: (key, decision field, revision).
CONTRACT_BATCHES = (("a4_4", "revision_4", "A4.4, SDK `3a38e61`, revision 4"),
                    ("a4_5", "revision_5", "A4.5, SDK `6e56c97`, revision 5"),
                    ("a4_6", "revision_6", "A4.6, SDK `a7e1155`, revision 6"),
                    ("a4_7", "revision_7", "A4.7, SDK `2586ada`, revision 7"),
                    ("a4_8", "revision_8", CONTRACT_REVISION))


class GenError(Exception):
    pass


# ---------------------------------------------------------------------------
# Small helpers
# ---------------------------------------------------------------------------

def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def dump_json(value) -> str:
    return json.dumps(value, indent=2, ensure_ascii=False) + "\n"


def rel(path: Path) -> str:
    try:
        return path.resolve().relative_to(REPO).as_posix()
    except ValueError:
        return str(path)


def contract_name(cap: str) -> str:
    return f"{CONTRACT_PREFIX}.{cap}"


def merge_patch(target, patch):
    """RFC 7386 JSON merge patch. Arrays and scalars replace; null deletes."""
    if not isinstance(patch, dict):
        return copy.deepcopy(patch)
    out = copy.deepcopy(target) if isinstance(target, dict) else {}
    for key, value in patch.items():
        if value is None:
            out.pop(key, None)
        else:
            out[key] = merge_patch(out.get(key), value)
    return out


def name_segment(text: str) -> str:
    """One segment of a dotted name (A4 revision 2): [a-z0-9][a-z0-9_-]*. `_` and `-` are kept."""
    s = re.sub(r"[^a-z0-9_-]+", "_", text.lower())
    s = re.sub(r"^[_-]+", "", s)
    s = re.sub(r"_{2,}", "_", s).rstrip("_")
    return s or "x"


def topic_name(producer: str, legacy_topic: str) -> str:
    """org.ozma.controller.<producer>.<legacy topic>; a final `*` stays a wildcard segment."""
    parts = [p for p in legacy_topic.split(".") if p]
    wildcard = bool(parts) and parts[-1] == "*"
    if wildcard:
        parts = parts[:-1]
    if parts and name_segment(parts[0]) == name_segment(producer):
        parts = parts[1:]
    return ".".join([contract_name(producer)] + [name_segment(p) for p in parts] + (["*"] if wildcard else []))


def wire_method(member: str) -> str:
    """RPC method name (A4 revision 2): dotted segments of [a-z0-9][a-z0-9_-]*, dots kept."""
    segs = [name_segment(p) for p in member.split(".") if p]
    s = ".".join(segs) or "x"
    if len(s) > 128:
        s = s[:119] + "." + sha256_bytes(member.encode())[:8]
    return s


def normalize_path(path: str, converters: dict | None = None) -> tuple[str, list[str], list[str]]:
    """OpenAPI/FastAPI path to an A4 path template. Returns (path, notes, issues).

    `converters` maps a parameter name to its FastAPI converter, read from the
    route decorator (OpenAPI drops converters). A final `{name:path}` stays a
    tail (also before a trailing slash); a `:path` converter anywhere else
    becomes `{name}` and is an issue, because A4 tails are final segments only.
    A trailing slash is kept: ABI 1.1 templates may end in `/`, and FastAPI
    matches a route declared with one only on paths that have it.
    """
    converters = converters or {}
    notes, issues = [], []
    segs = path.split("/")
    out = []
    for i, seg in enumerate(segs):
        m = re.fullmatch(r"\{([^}:]+)(?::([a-z]+))?\}", seg)
        if not m:
            out.append(seg)
            continue
        name, conv = m.group(1), m.group(2) or converters.get(m.group(1))
        norm = re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower()
        norm = re.sub(r"[^a-z0-9_]", "_", norm)
        if not re.match(r"^[a-z_]", norm):
            norm = "p_" + norm
        if norm != name:
            notes.append(f"parameter `{name}` renamed `{norm}`")
        last = i == len(segs) - 1 or (i == len(segs) - 2 and segs[-1] == "")
        if conv == "path" and last:
            out.append("{" + norm + ":path}")
            notes.append(f"`{{{name}:path}}` is a tail: matches one or more segments")
            continue
        if conv == "path":
            issues.append(f"mid-path `{{{name}:path}}` (FastAPI matches several segments) becomes `{{{norm}}}`, "
                          "one segment; A4 tails are final only")
        elif conv:
            notes.append(f"converter `:{conv}` on `{{{name}}}` dropped (A4 parameters are untyped segments)")
        out.append("{" + norm + "}")
    tmpl = "/".join(out)
    if len(tmpl) > 1 and tmpl.endswith("/"):
        notes.append("trailing slash kept: an ABI 1.1 template ending in `/` matches only paths ending in `/`")
    return tmpl, notes, issues


def route_id(path: str, suffix: str | None) -> str:
    segs = path.split("/")[1:]
    slash = path != "/" and path.endswith("/")
    if segs and segs[-1] == "":
        segs = segs[:-1]
    if segs[:2] == ["api", "v1"]:
        segs = segs[2:]
    if slash:
        segs = segs + ["slash"]
    slug = ".".join(re.sub(r"[^a-z0-9_-]+", "-", re.sub(r":path$", "", s.strip("{}")).lower()).strip("-") or "x"
                    for s in segs)
    slug = slug or "root"
    full = f"{slug}.{suffix}" if suffix else slug
    if not re.match(r"^[a-z0-9]", full):
        full = "r." + full
    if len(full) > 64:
        full = full[:55] + "." + sha256_bytes(f"{path}.{suffix}".encode())[:8]
    return full


# Path-template rules of A4 revision 4, as in tools/controller_capability.py
# (template, shape, overlaps, route_conflict, core_conflict). Reimplemented so
# the generator stays standard-library only; --verify runs the SDK's own. A
# trailing slash is a final ('static', '') token; the root '/' is only that.

def template(path: str) -> list[tuple[str, str]]:
    out = []
    for seg in path.split("/")[1:]:
        if seg.startswith("{") and seg.endswith(":path}"):
            out.append(("tail", seg[1:-6]))
        elif seg.startswith("{"):
            out.append(("param", seg[1:-1]))
        else:
            out.append(("static", seg))
    return out


def shape(path: str) -> tuple:
    return tuple((k, v if k == "static" else None) for k, v in template(path))


def _overlap(a, b) -> bool:
    if a and a[0][0] == "tail":
        return bool(b)
    if b and b[0][0] == "tail":
        return bool(a)
    if not a or not b:
        return not a and not b
    if a[0][0] == b[0][0] == "static" and a[0][1] != b[0][1]:
        return False
    return _overlap(a[1:], b[1:])


def _slash(tokens):
    if tokens and tokens[-1] == ("static", ""):
        return True, tokens[:-1]
    return False, tokens


def overlaps(p: str, q: str) -> bool:
    (slash_p, a), (slash_q, b) = _slash(template(p)), _slash(template(q))
    return slash_p == slash_q and _overlap(a, b)


def methods_of(route: dict) -> set:
    return set(route.get("methods") or HTTP_METHODS)


def route_conflict(a: dict, b: dict) -> bool:
    """Same shape, a shared method and the same kind: precedence cannot separate
    them. An http and a websocket route may share a template (ABI 1.1); core
    reserved routes have no kind and reserve both."""
    return (shape(a["path"]) == shape(b["path"]) and bool(methods_of(a) & methods_of(b))
            and a.get("kind") == b.get("kind"))


def core_conflict(core_route: dict, route: dict) -> bool:
    """A core route ending in a tail reserves its whole subtree for its methods,
    paths with a trailing slash included."""
    if not methods_of(core_route) & methods_of(route):
        return False
    if template(core_route["path"])[-1][0] == "tail":
        return overlaps(core_route["path"], route["path"]) or overlaps(core_route["path"] + "/", route["path"])
    return shape(core_route["path"]) == shape(route["path"])


def unauthenticated_write(route: dict) -> bool:
    return route["kind"] == "websocket" or bool(set(route["methods"]) - SAFE_METHODS)


# ---------------------------------------------------------------------------
# Inputs
# ---------------------------------------------------------------------------

class Inputs:
    def __init__(self):
        missing = [rel(p) for p in A3_FILES.values() if not p.exists()]
        if missing:
            raise GenError(f"missing A3 outputs: {missing}")
        self.ownership = json.loads(A3_FILES["ownership"].read_text())
        self.capmap = json.loads(A3_FILES["capability_map"].read_text())
        self.graph = json.loads(A3_FILES["callback_graph"].read_text())
        self.openapi = json.loads(A3_FILES["openapi_working_tree"].read_text())
        hashes = {k: d["inventory"]["controller_inventory_sha256"]
                  for k, d in (("ownership", self.ownership), ("capability_map", self.capmap),
                               ("callback_graph", self.graph))}
        if len(set(hashes.values())) != 1:
            raise GenError(f"A3 outputs disagree on the inventory hash: {hashes}")
        self.inventory_sha256 = next(iter(hashes.values()))
        self.input_sha256 = {rel(p): sha256_file(p) for p in A3_FILES.values()}
        self.capabilities = list(self.ownership["capabilities"])
        self._ast: dict[Path, tuple[str, ast.Module]] = {}
        self.middleware = Middleware(self)

    def parse(self, path: Path):
        if path not in self._ast:
            src = path.read_text(encoding="utf-8")
            self._ast[path] = (src, ast.parse(src, filename=str(path)))
        return self._ast[path]


def live_inventory_sha256() -> str:
    """Same method as tools/controller_migration/capability_map.py::inventory()."""
    files = sorted((p.relative_to(REPO).as_posix(), sha256_file(p))
                   for p in CONTROLLER.rglob("*.py")
                   if not any(x in SKIP_PARTS for x in p.relative_to(CONTROLLER).parts))
    return sha256_bytes("".join(f"{path}\t{digest}\n" for path, digest in files).encode())


# ---------------------------------------------------------------------------
# Scope rules of the auth middleware
# ---------------------------------------------------------------------------

class Middleware:
    def __init__(self, inputs: Inputs):
        src, tree = inputs.parse(CONTROLLER / "api.py")
        build = next(n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name == "build_app")
        consts, funcs = {}, {}
        for node in ast.walk(build):
            if isinstance(node, ast.Assign) and len(node.targets) == 1 \
                    and isinstance(node.targets[0], ast.Name) and node.targets[0].id in MIDDLEWARE_CONSTS:
                consts[node.targets[0].id] = ast.literal_eval(node.value)
            if isinstance(node, ast.FunctionDef) and node.name in MIDDLEWARE_FUNCS:
                funcs[node.name] = textwrap.dedent(ast.get_source_segment(src, node))
        missing = [n for n in MIDDLEWARE_CONSTS + MIDDLEWARE_FUNCS if n not in consts and n not in funcs]
        if missing:
            raise GenError(f"controller/api.py: middleware names not found: {missing}")
        self.changed = sorted(n for n, s in funcs.items() if sha256_bytes(s.encode()) != MIDDLEWARE_SHA256[n])
        self.funcs_sha256 = {n: sha256_bytes(s.encode()) for n, s in sorted(funcs.items())}
        ns = {"SCOPE_READ": "read", "SCOPE_WRITE": "write", "SCOPE_ADMIN": "admin", "__builtins__": {"any": any, "all": all, "len": len, "str": str, "isinstance": isinstance}}
        ns.update(consts)
        for name in MIDDLEWARE_FUNCS:
            exec(compile(funcs[name], "controller/api.py:" + name, "exec"), ns)  # noqa: S102 - repo source, pure
        self._required = ns["_required_scope"]
        self.consts = consts

    @staticmethod
    def concrete(path: str) -> str:
        return re.sub(r"\{[^}]+\}", "x", path)

    def exempt(self, method: str, path: str) -> str | None:
        """Why the middleware lets a request through without a scope, or None."""
        p = self.concrete(path)
        if p in self.consts["_AUTH_EXEMPT"]:
            return "auth-exempt path (_AUTH_EXEMPT)"
        if any(p.startswith(x) for x in self.consts["_AUTH_EXEMPT_PREFIXES"]):
            return "auth-exempt prefix (_AUTH_EXEMPT_PREFIXES)"
        if p.startswith("/static") or p == "/":
            return "static/root"
        if method in {"GET", "HEAD"} and (p in ("/ui", "/ui/") or p.startswith("/ui/")):
            return "UI shell"
        if method == "POST" and p.startswith("/api/v1/software/hosts/") and p.endswith("/inventory"):
            return "node software inventory ingest"
        if p.startswith("/api/v1/clipboard/sync/nodes/"):
            return "node clipboard sync"
        segs = p.split("/")
        if (method == "GET" and p.startswith("/api/v1/node-components/nodes/")) or (
                method == "POST" and len(segs) == 7
                and segs[:5] == ["", "api", "v1", "node-components", "nodes"] and segs[6] == "status"):
            return "node component token (distribution router)"
        if p in self.consts["_NODE_TOKEN_PATHS"]:
            return "per-node bearer token (_NODE_TOKEN_PATHS)"
        return None

    def scope(self, method: str, path: str) -> str:
        return self._required(method, self.concrete(path))


# ---------------------------------------------------------------------------
# Handler analysis (AST)
# ---------------------------------------------------------------------------

def _const_scope(node):
    if isinstance(node, ast.Name) and node.id in SCOPE_CONST:
        return SCOPE_CONST[node.id]
    if isinstance(node, ast.Attribute) and node.attr in SCOPE_CONST:
        return SCOPE_CONST[node.attr]
    if isinstance(node, ast.Constant) and node.value in SCOPE_RANK:
        return node.value
    return None


def _call_name(call: ast.Call) -> str | None:
    f = call.func
    if isinstance(f, ast.Name):
        return f.id
    if isinstance(f, ast.Attribute):
        return f.attr
    return None


def _walk_own(node):
    """ast.walk that does not descend into nested function definitions."""
    stack = list(ast.iter_child_nodes(node))
    while stack:
        n = stack.pop()
        yield n
        if not isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
            stack.extend(ast.iter_child_nodes(n))


def ann_schema(node) -> dict:
    """JSON Schema for a Python annotation expression (best effort)."""
    if node is None:
        return {}
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        try:
            return ann_schema(ast.parse(node.value, mode="eval").body)
        except SyntaxError:
            return {"description": f"python: {node.value}"}
    if isinstance(node, ast.Constant) and node.value is None:
        return {"type": "null"}
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        parts = []
        for side in (node.left, node.right):
            s = ann_schema(side)
            parts.extend(s["anyOf"] if set(s) == {"anyOf"} else [s])
        return {"anyOf": parts}
    if isinstance(node, ast.Name) or isinstance(node, ast.Attribute):
        name = node.id if isinstance(node, ast.Name) else node.attr
        return {"str": {"type": "string"}, "int": {"type": "integer"}, "float": {"type": "number"},
                "bool": {"type": "boolean"}, "dict": {"type": "object"}, "Dict": {"type": "object"},
                "list": {"type": "array"}, "List": {"type": "array"}, "bytes": {"type": "string", "contentEncoding": "base64"},
                "Any": {}, "None": {"type": "null"}}.get(name, {"description": f"python: {name}"})
    if isinstance(node, ast.Subscript):
        base = node.value.id if isinstance(node.value, ast.Name) else getattr(node.value, "attr", "")
        args = node.slice.elts if isinstance(node.slice, ast.Tuple) else [node.slice]
        if base in ("list", "List", "Sequence", "Iterable", "set", "tuple", "Tuple"):
            return {"type": "array", "items": ann_schema(args[0])} if args else {"type": "array"}
        if base in ("dict", "Dict", "Mapping"):
            out = {"type": "object"}
            if len(args) == 2 and ann_schema(args[1]):
                out["additionalProperties"] = ann_schema(args[1])
            return out
        if base == "Optional":
            return {"anyOf": [ann_schema(args[0]), {"type": "null"}]}
        if base == "Union":
            return {"anyOf": [ann_schema(a) for a in args]}
        if base == "Literal":
            return {"enum": [a.value for a in args if isinstance(a, ast.Constant)]}
    return {"description": "python: " + ast.unparse(node)}


def value_schema(node) -> dict:
    if isinstance(node, ast.Constant):
        v = node.value
        if isinstance(v, bool):
            return {"type": "boolean"}
        if isinstance(v, int):
            return {"type": "integer"}
        if isinstance(v, float):
            return {"type": "number"}
        if isinstance(v, str):
            return {"type": "string"}
        if v is None:
            return {}
    if isinstance(node, (ast.List, ast.ListComp, ast.Tuple)):
        return {"type": "array"}
    if isinstance(node, (ast.Dict, ast.DictComp)):
        return {"type": "object"}
    if isinstance(node, ast.Compare) or (isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not)):
        return {"type": "boolean"}
    if isinstance(node, ast.JoinedStr):
        return {"type": "string"}
    if isinstance(node, ast.Call) and _call_name(node) == "to_dict":
        return {"type": "object"}
    return {}


class Handler:
    """What the code of one route handler says."""

    def __init__(self, inputs: Inputs, file: str, line: int, name: str):
        self.file, self.line, self.name = file, line, name
        name = name.rsplit(":", 1)[-1].rsplit(".", 1)[-1]
        self.found = False
        self.scopes: set[str] = set()
        self.guards: list[str] = []
        self.errors: dict[int, set[str]] = defaultdict(set)
        self.body: dict | None = None
        self.response: dict | None = None
        self.decorator_paths: list[str] = []
        self.scope_notes: list[str] = []        # how a non-constant scope argument was resolved
        self.unresolved_args: list[str] = []    # scope arguments that could not be resolved
        self._inputs = inputs
        self._parent = None
        path = REPO / file
        if not path.exists():
            return
        src, tree = inputs.parse(path)
        fn, parent = self._find(tree, line, name)
        if fn is None:
            return
        self.found = True
        for dec in fn.decorator_list:
            if isinstance(dec, ast.Call):
                args = list(dec.args) + [k.value for k in dec.keywords if k.arg == "path"]
                self.decorator_paths += [a.value for a in args[:1] + args[1:]
                                         if isinstance(a, ast.Constant) and isinstance(a.value, str)
                                         and a.value.startswith("/")]
        helpers = {}
        if parent is not None:
            for n in ast.walk(parent):
                if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)) and n is not fn:
                    helpers.setdefault(n.name, n)
        self._parent = parent
        self._scan(fn, helpers)

    @staticmethod
    def _find(tree, line, name):
        best = (None, None)
        stack = [(tree, None)]
        while stack:
            node, parent = stack.pop()
            for child in ast.iter_child_nodes(node):
                if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    lines = {child.lineno} | {d.lineno for d in child.decorator_list}
                    if child.name == name and line in lines:
                        return child, node if not isinstance(node, ast.Module) else None
                    if child.name == name and best[0] is None:
                        best = (child, node if not isinstance(node, ast.Module) else None)
                stack.append((child, child if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) else parent))
        return best

    def converters(self, path: str) -> dict:
        """FastAPI converters of the decorator path that registers `path` (OpenAPI drops them)."""
        for d in self.decorator_paths:
            plain = re.sub(r"\{([^}:]+):[a-z]+\}", r"{\1}", d)
            if plain.rstrip("/") and (path.rstrip("/") == plain.rstrip("/") or path.rstrip("/").endswith(plain.rstrip("/"))):
                return dict(re.findall(r"\{([^}:]+):([a-z]+)\}", d))
        return {}

    def _resolve_scope_name(self, name: str) -> set[str]:
        """Scope of a name passed to a guard inside a router builder: a local
        assignment in the enclosing function (`admin_scope = SCOPE_ADMIN`), or a
        parameter of it bound at the builder's call sites (`build_router(...,
        SCOPE_ADMIN, ...)`, through `import ... as` aliases). Names that are
        neither (`request`) are not scope arguments and are ignored."""
        parent = self._parent
        if parent is None or not isinstance(parent, (ast.FunctionDef, ast.AsyncFunctionDef)):
            return set()
        cache = self._inputs.__dict__.setdefault("_assigned", {})
        if id(parent) not in cache:
            assigned = {}
            for n in _walk_own(parent):
                if isinstance(n, ast.Assign):
                    for t in n.targets:
                        if isinstance(t, ast.Name):
                            assigned.setdefault(t.id, n)
            cache[id(parent)] = assigned
        n = cache[id(parent)].get(name)
        if n is not None:
            s = _const_scope(n.value)
            if s:
                self.scope_notes.append(f"`{name}` = {s} ({self.file}:{n.lineno})")
                return {s}
            self.unresolved_args.append(f"{name} (assigned at {self.file}:{n.lineno})")
            return set()
        args = parent.args
        positional = [a.arg for a in args.posonlyargs + args.args]
        if name not in positional and name not in [a.arg for a in args.kwonlyargs]:
            return set()
        sites = builder_call_sites(self._inputs, self.file, parent.name)
        found, unresolved = set(), []
        for where, call in sites:
            bound = None
            if name in positional and positional.index(name) < len(call.args):
                bound = call.args[positional.index(name)]
            for k in call.keywords:
                if k.arg == name:
                    bound = k.value
            s = _const_scope(bound) if bound is not None else None
            if s is None:
                unresolved.append(where)
                continue
            found.add(s)
            self.scope_notes.append(f"`{name}` = {s} at the `{parent.name}` call site {where}")
        if unresolved or not sites:
            self.unresolved_args.append(f"{name} (call sites: {', '.join(unresolved) or 'none found'})")
        return found

    def _helper_guards(self, helper) -> bool:
        return any(isinstance(n, ast.Call) and _call_name(n) in SCOPE_GUARDS for n in ast.walk(helper))

    def _errors_in(self, node):
        for n in _walk_own(node):
            if isinstance(n, ast.Raise) and isinstance(n.exc, ast.Call) and _call_name(n.exc) == "HTTPException":
                args = list(n.exc.args)
                kw = {k.arg: k.value for k in n.exc.keywords}
                status = args[0] if args else kw.get("status_code")
                detail = args[1] if len(args) > 1 else kw.get("detail")
                if isinstance(status, ast.Constant) and isinstance(status.value, int):
                    text = ""
                    if isinstance(detail, ast.Constant):
                        text = str(detail.value)
                    elif isinstance(detail, ast.JoinedStr):
                        text = "".join(v.value if isinstance(v, ast.Constant) else "{" + ast.unparse(v.value) + "}"
                                       for v in detail.values)
                    elif detail is not None:
                        text = "<" + ast.unparse(detail)[:60] + ">"
                    self.errors[status.value].add(text)

    def _scan(self, fn, helpers):
        params = {a.arg: a for a in fn.args.args + fn.args.kwonlyargs}
        str_names = {n for n, a in params.items() if a.annotation is not None and ann_schema(a.annotation) == {"type": "string"}}
        body_var = None
        required, optional = {}, {}
        called_helpers = set()
        for n in _walk_own(fn):
            if isinstance(n, ast.Call):
                cname = _call_name(n)
                if cname in SCOPE_GUARDS or (cname in helpers and self._helper_guards(helpers[cname])):
                    for a in list(n.args) + [k.value for k in n.keywords]:
                        s = _const_scope(a)
                        if s:
                            self.scopes.add(s)
                        elif isinstance(a, ast.Name):
                            self.scopes |= self._resolve_scope_name(a.id)
                elif cname and cname.startswith("_require_"):
                    self.guards.append(cname)
                if isinstance(n.func, ast.Name) and n.func.id in helpers:
                    called_helpers.add(n.func.id)
            if isinstance(n, ast.Assign) and len(n.targets) == 1 and isinstance(n.targets[0], ast.Name):
                for m in ast.walk(n.value):
                    if isinstance(m, ast.Await) and isinstance(m.value, ast.Call) \
                            and isinstance(m.value.func, ast.Attribute) and m.value.func.attr == "json":
                        body_var = n.targets[0].id
        for h in sorted(called_helpers):
            self._errors_in(helpers[h])
            for n in ast.walk(helpers[h]):
                if isinstance(n, ast.Call) and _call_name(n) and _call_name(n).startswith("_require_") \
                        and _call_name(n) not in SCOPE_GUARDS:
                    self.guards.append(_call_name(n))
        self._errors_in(fn)
        if "body" in params and body_var is None:
            body_var = "body"
        assigned_from_body = {}
        if body_var:
            for n in _walk_own(fn):
                if isinstance(n, ast.Subscript) and isinstance(n.value, ast.Name) and n.value.id == body_var \
                        and isinstance(n.slice, ast.Constant) and isinstance(n.slice.value, str) \
                        and isinstance(n.ctx, ast.Load):
                    required.setdefault(n.slice.value, {})
                if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute) and n.func.attr == "get" \
                        and isinstance(n.func.value, ast.Name) and n.func.value.id == body_var \
                        and n.args and isinstance(n.args[0], ast.Constant):
                    key = n.args[0].value
                    sch = value_schema(n.args[1]) if len(n.args) > 1 else {}
                    if len(n.args) > 1 and isinstance(n.args[1], ast.Constant) and n.args[1].value is not None:
                        sch = dict(sch, default=n.args[1].value)
                    optional[key] = sch
                if isinstance(n, ast.Assign) and len(n.targets) == 1 and isinstance(n.targets[0], ast.Name) \
                        and isinstance(n.value, ast.Call) and isinstance(n.value.func, ast.Attribute) \
                        and n.value.func.attr == "get" and isinstance(n.value.func.value, ast.Name) \
                        and n.value.func.value.id == body_var and n.value.args \
                        and isinstance(n.value.args[0], ast.Constant):
                    assigned_from_body[n.targets[0].id] = n.value.args[0].value
            props = {}
            for k in sorted(set(required) | set(optional)):
                props[k] = dict(optional.get(k, {}))
                if k in required:
                    props[k].pop("default", None)
            uses_kwargs = any(isinstance(n, ast.keyword) and n.arg is None and isinstance(n.value, ast.Name)
                              and n.value.id == body_var for n in _walk_own(fn))
            self.body = {"type": "object", "properties": props}
            if required:
                self.body["required"] = sorted(required)
            if uses_kwargs:
                self.body["x-ozma-note"] = "body is passed through as keyword arguments (open set of keys)"
        dict_returns = []
        for n in _walk_own(fn):
            if isinstance(n, ast.Return) and n.value is not None:
                if isinstance(n.value, ast.Dict) and all(isinstance(k, ast.Constant) for k in n.value.keys if k is not None):
                    dict_returns.append(n.value)
                elif isinstance(n.value, ast.Call) and _call_name(n.value) == "to_dict":
                    dict_returns.append("object")
        if dict_returns:
            props, seen = {}, []
            for d in dict_returns:
                if d == "object":
                    seen.append(set())
                    continue
                keys = set()
                for k, v in zip(d.keys, d.values):
                    if k is None:
                        continue
                    sch = value_schema(v)
                    if isinstance(v, ast.Name) and (v.id in str_names or v.id in assigned_from_body):
                        sch = {"type": "string"} if v.id in str_names or optional.get(assigned_from_body.get(v.id), {}).get("type") == "string" else sch
                    props.setdefault(k.value, sch)
                    keys.add(k.value)
                seen.append(keys)
            if all(isinstance(d, ast.Dict) for d in dict_returns):
                self.response = {"type": "object", "properties": dict(sorted(props.items()))}
                common = set.intersection(*seen) if seen else set()
                if common:
                    self.response["required"] = sorted(common)
            else:
                self.response = {"type": "object"}


def _controller_sources() -> list[Path]:
    return sorted(p for p in CONTROLLER.rglob("*.py")
                  if not any(x in SKIP_PARTS for x in p.relative_to(CONTROLLER).parts))


def builder_call_sites(inputs: Inputs, file: str, func: str) -> list[tuple[str, ast.Call]]:
    """Calls of the module-level function `func` defined in `file`, across the
    controller: by name in its own module, and through `from <module> import
    func [as alias]` elsewhere. Returns (file:line, call) pairs in source order."""
    key = (file, func)
    cache = inputs.__dict__.setdefault("_call_sites", {})
    if key in cache:
        return cache[key]
    module = Path(file).with_suffix("").relative_to("controller").as_posix().replace("/", ".")
    out = []
    for path in _controller_sources():
        text = path.read_text(encoding="utf-8")
        if func not in text:
            continue
        _, tree = inputs.parse(path)
        names = {func} if path == REPO / file else set()
        for n in ast.walk(tree):
            if isinstance(n, ast.ImportFrom) and n.module and \
                    (n.module == module or n.module.endswith("." + module) or module.endswith("." + n.module)):
                for a in n.names:
                    if a.name == func:
                        names.add(a.asname or a.name)
        for n in ast.walk(tree):
            if isinstance(n, ast.Call) and isinstance(n.func, ast.Name) and n.func.id in names:
                out.append((f"{rel(path)}:{n.lineno}", n))
    out.sort(key=lambda x: (x[0].rsplit(":", 1)[0], int(x[0].rsplit(":", 1)[1])))
    cache[key] = out
    return out


def function_signature(inputs: Inputs, module: str, member: str):
    """Find def <member> in controller/<module>.py; return (request schema, response schema, location)."""
    candidates = [CONTROLLER / (module.replace(".", "/") + ".py"), CONTROLLER / module.replace(".", "/") / "__init__.py"]
    path = next((p for p in candidates if p.exists()), None)
    if path is None or not re.match(r"^[A-Za-z_][A-Za-z0-9_]*$", member):
        return None
    _, tree = inputs.parse(path)
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == member:
            args = node.args
            pos = args.posonlyargs + args.args
            defaults = [None] * (len(pos) - len(args.defaults)) + list(args.defaults)
            props, required = {}, []
            for a, d in list(zip(pos, defaults)) + list(zip(args.kwonlyargs, args.kw_defaults)):
                if a.arg in ("self", "cls"):
                    continue
                sch = ann_schema(a.annotation)
                if d is not None and isinstance(d, ast.Constant) and d.value is not None:
                    sch = dict(sch, default=d.value)
                props[a.arg] = sch
                if d is None:
                    required.append(a.arg)
            req = {"type": "object", "additionalProperties": False, "properties": props}
            if required:
                req["required"] = required
            resp = ann_schema(node.returns) if node.returns is not None else {}
            loc = f"{rel(path)}:{node.lineno}"
            return req, resp, loc, isinstance(node, ast.AsyncFunctionDef)
    return None


QREF_FIELD = re.compile(r"(^|_)(user_id|owner_id|owner_user_id|user|session|session_id|principal|by|grantee|grantor)$")


def mark_qref(schema: dict) -> dict:
    """Flag legacy identity fields that must become {mesh, id} (A4-QREF)."""
    for name, sub in schema.get("properties", {}).items():
        if QREF_FIELD.search(name):
            sub["x-ozma-todo"] = "A4-QREF: legacy unqualified identity; becomes {mesh, id} pending the joint A4 review"
    return schema


def event_data_schema(inputs: Inputs, source: str) -> dict:
    """Infer the data of an event from the dict literal published at source (file:line)."""
    file, _, line = source.rpartition(":")
    path = REPO / file
    if not path.exists() or not line.isdigit():
        return {"type": "object"}
    _, tree = inputs.parse(path)
    best = None
    for node in ast.walk(tree):
        if isinstance(node, ast.Dict) and node.lineno <= int(line) <= (node.end_lineno or node.lineno):
            keys = [k.value for k in node.keys if isinstance(k, ast.Constant)]
            if "type" in keys and (best is None or node.lineno >= best.lineno):
                best = node
    if best is None:
        return {"type": "object"}
    props = {}
    for k, v in zip(best.keys, best.values):
        if isinstance(k, ast.Constant) and k.value != "type":
            props[k.value] = value_schema(v)
    return {"type": "object", "properties": dict(sorted(props.items())), "required": sorted(props)}


# ---------------------------------------------------------------------------
# OpenAPI shapes
# ---------------------------------------------------------------------------

def _collect_refs(schema, out: set):
    if isinstance(schema, dict):
        ref = schema.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/components/schemas/"):
            out.add(ref.rsplit("/", 1)[1])
        for v in schema.values():
            _collect_refs(v, out)
    elif isinstance(schema, list):
        for v in schema:
            _collect_refs(v, out)


def _rewrite_refs(schema):
    if isinstance(schema, dict):
        return {k: ("#/$defs/openapi." + v.rsplit("/", 1)[1] if k == "$ref" and isinstance(v, str)
                    and v.startswith("#/components/schemas/") else _rewrite_refs(v))
                for k, v in schema.items()}
    if isinstance(schema, list):
        return [_rewrite_refs(v) for v in schema]
    return schema


def _generic(schema) -> bool:
    return not schema or (schema.get("type") == "object" and not schema.get("properties") and "$ref" not in schema)


def openapi_op(inputs: Inputs, path: str, method: str) -> dict:
    return inputs.openapi.get("paths", {}).get(path, {}).get(method.lower(), {})


# ---------------------------------------------------------------------------
# Building one capability
# ---------------------------------------------------------------------------

def load_overrides(out_dir: Path, cap: str) -> tuple[dict, str | None]:
    for base in (out_dir, CAPS_DIR):
        p = base / cap / "overrides.json"
        if p.exists():
            return json.loads(p.read_text()), sha256_file(p)
    return {}, None


def cap_operations(inputs: Inputs, cap: str) -> list[dict]:
    ops = []
    for path, entry in sorted(inputs.ownership["paths"].items()):
        if entry["owner"] != cap:
            continue
        for op in entry["operations"]:
            ops.append({"path": path, "method": op["method"].upper(), "handler": op["handler"],
                        "file": op["file"], "line": op["line"], "kind": "http", "source": entry["spec"]})
    for h in inputs.ownership.get("handlers_not_in_openapi", []):
        if h["owner"] != cap:
            continue
        file, _, line = h["location"].rpartition(":")
        ws = h["kind"] == "websocket"
        ops.append({"path": h["path"], "method": "GET" if ws else h["method"].upper(), "handler": h["handler"],
                    "file": file, "line": int(line), "kind": "websocket" if ws else "http",
                    "source": h["kind"]})
    return sorted(ops, key=lambda o: (o["path"], HTTP_METHODS.index(o["method"]) if o["method"] in HTTP_METHODS else 99))


NODE_CREDENTIAL_EXEMPT = ("per-node bearer token", "node component token", "node software inventory",
                          "node clipboard sync")
ROUTE_OVERRIDE_KEYS = {"scope", "auth", "timeout_ms", "max_body_bytes", "reason", "local_policy",
                       "principals", "client_cert", "max_message_bytes", "credential", "forward", "browser_session"}
# Route fields of ABI 1.1 an override may set (revision 4); each makes the manifest minor 1.
ROUTE_ABI11_FIELDS = ("principals", "client_cert", "max_message_bytes")
# Route fields of ABI 1.2 an override may set (revision 5); each makes the manifest minor 2.
ROUTE_ABI12_FIELDS = ("credential", "forward")
# Route fields of ABI 1.4 an override may set (revision 7); each makes the manifest minor 4.
ROUTE_ABI14_FIELDS = ("browser_session",)
BROWSER_SESSION_MODES = ("optional",)
# Local policy keys generated from a route field instead of route `local_policy`
# listings: the field is the declaration, and the set check rejects a listing of a
# route without it (revision 5 credential routes, revision 7 for 1.4 manifests).
POLICY_FROM_FIELD = {"credential_routes": "credential", "browser_session_optional": "browser_session"}
# Core-local route listings that a 1.1 manifest declares as route fields instead.
POLICY_REPLACED_BY = {"node_credentials": "principals", "client_certificates": "client_cert"}

def check_credential(where: str, cred, auth: str, kind: str) -> str:
    """Validate a route `credential` override (revision 5, Credential routes) and
    return its description for the route basis."""
    if not isinstance(cred, dict) or set(cred) - {"kind", "sources"} or not {"kind", "sources"} <= set(cred):
        raise GenError(f"{where}.credential must be {{kind, sources}}")
    if not isinstance(cred["kind"], str) or not CREDENTIAL_KIND_RE.match(cred["kind"]):
        raise GenError(f"{where}.credential.kind must match {CREDENTIAL_KIND_RE.pattern}")
    sources = cred["sources"]
    if not isinstance(sources, list) or not 1 <= len(sources) <= 4:
        raise GenError(f"{where}.credential.sources must list one to four sources")
    seen, shown = set(), []
    for src in sources:
        if not isinstance(src, dict) or set(src) - {"in", "name", "scheme"} or src.get("in") not in ("header", "query"):
            raise GenError(f"{where}.credential source {src!r}: needs in (header or query), name, optional scheme")
        name = src.get("name")
        if not isinstance(name, str) or not CREDENTIAL_NAME_RE.match(name):
            raise GenError(f"{where}.credential source name {name!r} is invalid")
        if (src["in"], name) in seen:
            raise GenError(f"{where}.credential source {src['in']} {name} is repeated")
        seen.add((src["in"], name))
        if "scheme" in src and (src["scheme"] != "bearer" or src["in"] != "header"):
            raise GenError(f"{where}.credential source {name}: scheme is `bearer`, on header sources only")
        if src["in"] == "header":
            if name != name.lower() or name in CREDENTIAL_SOURCE_FORBIDDEN or name.startswith("ozma-"):
                raise GenError(f"{where}.credential source header {name} is not a credential source")
            if name == "authorization" and auth != "none":
                raise GenError(f"{where}.credential: authorization is a source only on an auth none route (the edge "
                               "authenticates the principal with it)")
        elif name == "token" and kind == "websocket" and auth != "none":
            raise GenError(f"{where}.credential: ?token= is a source only on an auth none websocket route")
        shown.append(f"{src['in']} `{name}`" + (" (Bearer)" if src.get("scheme") else ""))
    return f"credential `{cred['kind']}` from " + ", then ".join(shown)


def check_browser_session(where: str, mode, auth: str, kind: str, methods) -> str:
    """Validate a route `browser_session` override (revision 7, *Optional browser
    session*), as tools/controller_capability.py check_optional_session: only
    `optional`, only on an auth none http route whose methods are all safe (the
    route has no Origin check, and a browser sends the cookie cross-site)."""
    if mode not in BROWSER_SESSION_MODES:
        raise GenError(f"{where}.browser_session must be \"optional\"")
    if auth != "none":
        raise GenError(f"{where}.browser_session needs auth none; an authenticated route uses local policy "
                       "browser_session")
    if kind != "http":
        raise GenError(f"{where}.browser_session is for http routes")
    if set(methods) - SAFE_METHODS:
        raise GenError(f"{where}.browser_session allows only GET, HEAD and OPTIONS")
    return ("browser_session optional (ABI 1.4): the edge validates `ozma_session` when present; a valid session "
            "adds the user principal, `scopes`, `session` and `auth_method: browser_session`, an invalid one "
            "`auth_failed: true`; never 401 or 403 from the edge")


def check_forward(where: str, fwd, kind: str) -> str:
    """Validate a route `forward` override (revision 5, Edge-forward responses)
    and return its description for the route basis."""
    if kind != "http":
        raise GenError(f"{where}.forward is for http routes")
    if not isinstance(fwd, dict) or set(fwd) - {"errors", "headers", "pass_typed", "content_types"}:
        raise GenError(f"{where}.forward must be {{errors?, headers?, pass_typed?, content_types?}}")
    if fwd.get("errors", "map") not in ("map", "relay"):
        raise GenError(f"{where}.forward.errors must be map or relay")
    typed = check_pass_typed(where, fwd["pass_typed"], fwd.get("errors", "map")) if "pass_typed" in fwd else ""
    headers = fwd.get("headers", {})
    if not isinstance(headers, dict) or set(headers) - {"keep", "add"}:
        raise GenError(f"{where}.forward.headers must be {{keep?, add?}}")
    keep, add = headers.get("keep"), headers.get("add", {})
    if keep is not None and (not isinstance(keep, list) or len(set(keep)) != len(keep) or len(keep) > 32):
        raise GenError(f"{where}.forward.headers.keep must be a list of at most 32 distinct names")
    if not isinstance(add, dict) or len(add) > 16 or any(not isinstance(v, str) or len(v) > 1024
                                                          for v in add.values()):
        raise GenError(f"{where}.forward.headers.add must map at most 16 names to strings")
    for name in list(keep or []) + list(add):
        if (not isinstance(name, str) or not FORWARD_HEADER_RE.match(name) or name in FORWARD_HEADERS_FORBIDDEN
                or name.startswith(("ozma-", "access-control-"))):
            raise GenError(f"{where}.forward header {name!r} is not allowed")
    types = ""
    if "content_types" in fwd:
        # Revision 8 (ABI 1.5), as tools/controller_capability.py check_forward_policy.
        ct = fwd["content_types"]
        if (not isinstance(ct, list) or not 1 <= len(ct) <= 16 or len(set(map(str, ct))) != len(ct)
                or any(not isinstance(t, str) or not MEDIA_TYPE_RE.match(t) for t in ct)):
            raise GenError(f"{where}.forward.content_types must list 1 to 16 distinct lowercase type/subtype media "
                           "types without parameters")
        for name in ("content-type", "x-content-type-options"):
            if name in add:
                raise GenError(f"{where}.forward.content_types sets {name}; headers.add may not")
        types = ("content types " + ", ".join(f"`{t}`" for t in ct)
                 + " only (ABI 1.5; others 502 `node_content_type_rejected`, `nosniff`)")
    kept = FORWARD_HEADERS_DEFAULT if keep is None else keep
    return (f"forward errors {fwd.get('errors', 'map')}, keeps "
            + (", ".join(f"`{h}`" for h in kept) or "no node header")
            + (" (default)" if keep is None else "")
            + ("".join(f", sets `{k}: {v}`" for k, v in sorted(add.items())))
            + (f"; {types}" if types else "")
            + (f"; {typed}" if typed else ""))


# ABI 1.3 typed-error matchers (revision 6, *Typed node errors*), as the schema
# $defs typedErrorMatcher/typedErrorBody/typedErrorProperty and
# tools/controller_capability.py check_forward_policy.
NODE_CREDENTIAL_STATUSES = frozenset({401, 403})
TYPED_PROPERTY_TYPES = ("string", "integer", "number", "boolean", "null", "object", "array")
_TYPED_LIT = r"(?:[A-Za-z0-9_-]|\\\.){1,64}"
TYPED_PATTERN_RE = re.compile(rf"^\^(?:{_TYPED_LIT}|\({_TYPED_LIT}(?:\|{_TYPED_LIT}){{0,7}}\))$")
JSON_SAFE_INT = 2 ** 53 - 1


def _typed_scalar_ok(value) -> bool:
    if value is None or isinstance(value, bool):
        return True
    if isinstance(value, int):
        return -JSON_SAFE_INT <= value <= JSON_SAFE_INT
    return isinstance(value, str) and len(value) <= 256


def _typed_type_is(value, name: str) -> bool:
    if name == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if name == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    return {"string": str, "boolean": bool, "null": type(None), "object": dict, "array": list}[name] is type(value)


def typed_prefixes(pattern: str) -> list[str]:
    """The literal prefixes of a pass_typed pattern (`^lit` or `^(lit|...)`, `\\.` a dot)."""
    body = pattern[1:]
    if body.startswith("("):
        body = body[1:-1]
    return [alt.replace("\\.", ".") for alt in body.split("|")]


def check_pass_typed(where: str, matchers, errors: str) -> str:
    """Validate route `forward.pass_typed` (ABI 1.3) and return its description."""
    where = f"{where}.forward.pass_typed"
    if errors != "map":
        raise GenError(f"{where} needs errors map; relay already passes every node error")
    if not isinstance(matchers, list) or not 1 <= len(matchers) <= 8:
        raise GenError(f"{where} must list one to eight matchers")
    shown = []
    for i, m in enumerate(matchers):
        w = f"{where}[{i}]"
        if not isinstance(m, dict) or set(m) != {"status", "body"}:
            raise GenError(f"{w} must be exactly {{status, body}}")
        statuses = m["status"]
        if not isinstance(statuses, list) or not 1 <= len(statuses) <= 16:
            raise GenError(f"{w}.status must list one to sixteen statuses or ranges")
        st_text = []
        for st in statuses:
            if isinstance(st, int) and not isinstance(st, bool):
                if not 400 <= st <= 599:
                    raise GenError(f"{w}.status {st} is not within 400-599")
                if st in NODE_CREDENTIAL_STATUSES:
                    raise GenError(f"{w}.status lists {st}: a node 401 or 403 is never passed")
                st_text.append(str(st))
            elif isinstance(st, dict) and set(st) == {"from", "to"} and all(
                    isinstance(st[k], int) and not isinstance(st[k], bool) and 400 <= st[k] <= 599 for k in st):
                if st["from"] > st["to"]:
                    raise GenError(f"{w}.status range {st['from']}-{st['to']} is empty")
                st_text.append(f"{st['from']}-{st['to']}")
            else:
                raise GenError(f"{w}.status entry {st!r} is not a status or a range {{from, to}} within 400-599")
        body = m["body"]
        if not isinstance(body, dict) or set(body) - {"type", "required", "properties"} or body.get("type") != "object":
            raise GenError(f"{w}.body root is {{type: object, required, properties?}}")
        req = body.get("required")
        if (not isinstance(req, list) or not 1 <= len(req) <= 16 or len(set(req)) != len(req)
                or any(not isinstance(n, str) or not 1 <= len(n) <= 64 for n in req)):
            raise GenError(f"{w}.body.required must name one to sixteen distinct members")
        props = body.get("properties", {})
        if not isinstance(props, dict) or len(props) > 16:
            raise GenError(f"{w}.body.properties must map at most sixteen members")
        p_text = []
        for name, prop in props.items():
            pw = f"{w}.body.properties[{name!r}]"
            if not 1 <= len(name) <= 64:
                raise GenError(f"{pw}: member names are 1 to 64 characters")
            if not isinstance(prop, dict) or not prop or set(prop) - {"type", "const", "enum", "pattern"}:
                raise GenError(f"{pw} has one or more of type, const, enum, pattern and nothing else")
            if "type" in prop and prop["type"] not in TYPED_PROPERTY_TYPES:
                raise GenError(f"{pw}.type must be one of {list(TYPED_PROPERTY_TYPES)}")
            values = ([prop["const"]] if "const" in prop else []) + list(prop.get("enum", []))
            if "enum" in prop and (not isinstance(prop["enum"], list) or not 1 <= len(prop["enum"]) <= 16):
                raise GenError(f"{pw}.enum lists one to sixteen values")
            for v in values:
                if not _typed_scalar_ok(v):
                    raise GenError(f"{pw}: {v!r} is not a string of at most 256 characters, a safe integer, a "
                                   "boolean or null")
                if "type" in prop and not _typed_type_is(v, prop["type"]):
                    raise GenError(f"{pw}: {json.dumps(v)} is not of type {prop['type']}")
            if "pattern" in prop:
                if prop.get("type") != "string":
                    raise GenError(f"{pw}: pattern needs type string")
                if not isinstance(prop["pattern"], str) or not TYPED_PATTERN_RE.match(prop["pattern"]):
                    raise GenError(f"{pw}.pattern must be ^lit or ^(lit|...) with up to eight literals of "
                                   "[A-Za-z0-9_-] and \\. for a dot")
            t = []
            if "type" in prop:
                t.append(prop["type"])
            if "const" in prop:
                t.append(f"= {json.dumps(prop['const'])}")
            if "enum" in prop:
                t.append("in " + ", ".join(json.dumps(v) for v in prop["enum"]))
            if "pattern" in prop:
                t.append("starting " + " or ".join(f"`{x}`" for x in typed_prefixes(prop["pattern"])))
            p_text.append(f"`{name}` " + " ".join(t))
        shown.append(f"{'/'.join(st_text)} with {', '.join('`' + n + '`' for n in req)}"
                     + (f" ({'; '.join(p_text)})" if p_text else ""))
    return "passes typed node errors (ABI 1.3): " + " | ".join(shown)


# Generated findings an overrides.json may mark as reviewed, with a decision
# (`reviewed.<kind>.<key>`). A reviewed finding is rendered with its decision
# and is not counted as a blocker; an entry that matches no finding is an error.
REVIEW_KINDS = {
    "mid_path": "mid-path `:path` parameter; key `METHOD /path` (A3 form), `template` must equal the generated template",
    "published_pattern": "published topic pattern; key the legacy pattern, `topics` the concrete topics declared instead",
    "node_credential": "auth none route whose legacy code authenticates a node or the caller itself; key `METHOD /path`",
    "precedence": ("literal/parameter pair whose legacy registration order disagrees with A4 precedence and that "
                   "`dead_routes` cannot express (the A4 winner also serves other paths); key `METHOD <winner path> "
                   "over <loser path>` (A3 paths)"),
}


class Review:
    """The `reviewed` section of one overrides.json, and which entries matched."""

    def __init__(self, cap: str, spec: dict, open_issue_ids: set):
        unknown = sorted(set(spec) - set(REVIEW_KINDS))
        if unknown:
            raise GenError(f"{cap}/overrides.json: unknown reviewed kinds {unknown}; known: {sorted(REVIEW_KINDS)}")
        self.cap, self.spec, self.used, self.rows = cap, spec, set(), []
        for kind, entries in spec.items():
            for key, entry in entries.items():
                if not isinstance(entry, dict) or not str(entry.get("decision", "")).strip():
                    raise GenError(f"{cap}/overrides.json: reviewed.{kind}[{key!r}] needs a non-empty decision")
                extra = sorted(set(entry) - {"decision", "issue", "template", "topics"})
                if extra:
                    raise GenError(f"{cap}/overrides.json: reviewed.{kind}[{key!r}] has unknown keys {extra}")
                if "issue" in entry and entry["issue"] not in open_issue_ids:
                    raise GenError(f"{cap}/overrides.json: reviewed.{kind}[{key!r}].issue {entry['issue']!r} is "
                                   f"not an open issue here or a core decision")

    def take(self, kind: str, key: str, finding: str):
        """The reviewed entry for this finding (and record it), or None."""
        entry = self.spec.get(kind, {}).get(key)
        if entry is None:
            return None
        self.used.add((kind, key))
        self.rows.append({"kind": kind, "key": key, "finding": finding, **entry})
        return entry

    def check_unused(self):
        stale = sorted(f"{k}[{key!r}]" for k, entries in self.spec.items() for key in entries
                       if (k, key) not in self.used)
        if stale:
            raise GenError(f"{self.cap}/overrides.json: reviewed entries match no generated finding: {stale}")


def subsumes(general: str, specific: str) -> bool:
    """Whether every path the template `specific` matches is also matched by `general`
    (a parameter covers any one segment, a tail the rest; same trailing slash)."""
    (slash_g, g), (slash_s, sp) = _slash(template(general)), _slash(template(specific))
    if slash_g != slash_s:
        return False
    for i, tok in enumerate(g):
        if tok[0] == "tail":
            return len(sp) > i
        if i >= len(sp) or sp[i][0] == "tail":
            return False
        if tok[0] == "static" and sp[i] != tok:
            return False
    return len(g) == len(sp)


def dead_routes_of(inputs: Inputs, cap: str, spec: dict) -> dict:
    """Validate `dead_routes`: legacy handlers declared unreachable today. Each
    names an operation A3 assigns to the capability, a reason, and optionally
    the live operation that shadows it (`shadowed_by`), which must have the
    same method, match every path the dead one matches (the same shape, or a
    parameter where the dead route has a literal segment) and be registered
    earlier in the same file and function (FastAPI serves the first registered
    route). Returns key -> entry."""
    ops = {f"{o['method']} {o['path']}": o for o in cap_operations(inputs, cap)}
    out = {}
    for key, entry in spec.items():
        if key not in ops:
            raise GenError(f"{cap}/overrides.json: dead_routes[{key!r}] is not an A3 operation of {cap}")
        if not isinstance(entry, dict) or not str(entry.get("reason", "")).strip():
            raise GenError(f"{cap}/overrides.json: dead_routes[{key!r}] needs a reason")
        extra = sorted(set(entry) - {"reason", "shadowed_by", "issue"})
        if extra:
            raise GenError(f"{cap}/overrides.json: dead_routes[{key!r}] has unknown keys {extra}")
        by = entry.get("shadowed_by")
        if by is not None:
            if by not in ops or by in spec:
                raise GenError(f"{cap}/overrides.json: dead_routes[{key!r}].shadowed_by {by!r} is not a live A3 "
                               f"operation of {cap}")
            dead, live = ops[key], ops[by]
            dp, _, _ = normalize_path(dead["path"], Handler(inputs, dead["file"], dead["line"],
                                                            dead["handler"]).converters(dead["path"]))
            lp, _, _ = normalize_path(live["path"], Handler(inputs, live["file"], live["line"],
                                                            live["handler"]).converters(live["path"]))
            if dead["method"] != live["method"] or not (shape(dp) == shape(lp) or subsumes(lp, dp)):
                raise GenError(f"{cap}/overrides.json: dead_routes[{key!r}] is not shadowed by {by!r} "
                               "(different method, or the live template does not match every path of the dead one)")
            if dead["file"] != live["file"] or live["line"] >= dead["line"]:
                raise GenError(f"{cap}/overrides.json: dead_routes[{key!r}]: {by!r} is not registered before it "
                               f"in the same file ({live['file']}:{live['line']} vs {dead['file']}:{dead['line']})")
            d_fn = Handler(inputs, dead["file"], dead["line"], dead["handler"])._parent
            l_fn = Handler(inputs, live["file"], live["line"], live["handler"])._parent
            if d_fn is None or d_fn is not l_fn:
                raise GenError(f"{cap}/overrides.json: dead_routes[{key!r}]: {by!r} is not registered in the same "
                               "function, so registration order cannot be read from the source")
        out[key] = dict(entry, file=ops[key]["file"], line=ops[key]["line"], handler=ops[key]["handler"])
    return out


def core_routes_of(inputs: Inputs, cap: str, spec) -> dict:
    """Validate `core_routes` (GEN-7): operations A3 assigns to the capability
    that the core serves instead, by a recorded core decision. Each names an A3
    operation of the capability and `{decision, reason}`. Returns key -> entry
    with the A3 operation (the core's route table takes it; the capability's
    route gate excludes it, listed, never silently)."""
    if not isinstance(spec, dict):
        raise GenError(f"{cap}/overrides.json: core_routes must map operations to {{decision, reason}}")
    ops = {f"{o['method']} {o['path']}": o for o in cap_operations(inputs, cap)}
    out = {}
    for key, entry in spec.items():
        if key not in ops:
            raise GenError(f"{cap}/overrides.json: core_routes[{key!r}] is not an A3 operation of {cap}")
        if (not isinstance(entry, dict) or set(entry) != {"decision", "reason"}
                or not str(entry["reason"]).strip() or not str(entry["decision"]).strip()):
            raise GenError(f"{cap}/overrides.json: core_routes[{key!r}] needs exactly decision and reason")
        out[key] = dict(entry, op=ops[key])
    return out


def moved_core_ops(inputs: Inputs, out_dir: Path) -> list[dict]:
    """A3 operations of every capability that its overrides move to the core
    (`core_routes`), as core operations tagged with their A3 owner."""
    out = []
    for c in inputs.capabilities:
        if c == CORE:
            continue
        cov, _ = load_overrides(out_dir, c)
        for key, entry in sorted(core_routes_of(inputs, c, cov.get("core_routes", {})).items()):
            out.append(dict(entry["op"], moved_from=c, moved_decision=entry["decision"],
                            moved_reason=entry["reason"]))
    return out


NEW_ROUTE_KEYS = {"scope", "auth", "reason", "local_policy", "credential", "timeout_ms", "max_body_bytes",
                  "kind", "issue", "browser_session"}


def new_routes_of(inputs: Inputs, cap: str, spec, policy_defs: dict) -> list[dict]:
    """Validate `new_routes` (GEN-7): routes the contract adds that no legacy
    handler serves (A3 has no operation for them). Each is `"METHOD path"` ->
    `{scope | auth: none, reason, local_policy?, credential?, timeout_ms?,
    max_body_bytes?, issue?}`. Returns one detail per entry; the route gate
    lists them apart from the A3 comparison."""
    if not isinstance(spec, dict):
        raise GenError(f"{cap}/overrides.json: new_routes must map \"METHOD path\" to route fields")
    a3 = {(op["method"], op["path"]) for c in inputs.capabilities for op in cap_operations(inputs, c)}
    out = []
    for key, entry in sorted(spec.items()):
        method, _, path = key.partition(" ")
        where = f"{cap}/overrides.json: new_routes[{key!r}]"
        if method not in HTTP_METHODS or not PATH_RE.match(path):
            raise GenError(f"{where}: key must be `METHOD /a4/template`")
        if (method, path) in a3 or openapi_op(inputs, path, method):
            raise GenError(f"{where}: legacy serves or documents this operation; it is not a new route")
        if not isinstance(entry, dict) or set(entry) - NEW_ROUTE_KEYS or not str(entry.get("reason", "")).strip():
            raise GenError(f"{where}: needs reason and only {sorted(NEW_ROUTE_KEYS)}")
        if ("scope" in entry) == (entry.get("auth") == "none") or ("auth" in entry and entry["auth"] != "none"):
            raise GenError(f"{where}: set exactly one of scope or auth none")
        if "scope" in entry and entry["scope"] not in SCOPE_RANK:
            raise GenError(f"{where}.scope invalid")
        kind = entry.get("kind", "http")
        if kind != "http":
            raise GenError(f"{where}.kind: only http routes may be added")
        auth = "none" if entry.get("auth") == "none" else "required"
        basis = [f"new route (no legacy handler): {entry['reason']}"]
        if "credential" in entry:
            basis.append(check_credential(where, entry["credential"], auth, kind)
                         + ": the edge forwards it only as `context.credential`")
        if "browser_session" in entry:
            basis.append(check_browser_session(where, entry["browser_session"], auth, kind, [method]))
        keys = entry.get("local_policy", [])
        if not isinstance(keys, list) or len(set(keys)) != len(keys):
            raise GenError(f"{where}.local_policy must be a list of distinct keys")
        for k in keys:
            if k not in policy_defs or k == "unauthenticated" or policy_defs[k].get("per", "route") != "route":
                raise GenError(f"{where}.local_policy names {k!r}, not a route key of core local_policy")
        override = {f: entry[f] for f in ("credential", "timeout_ms", "max_body_bytes", "browser_session")
                    if f in entry}
        out.append({"key": key, "method": method, "path": path, "tpath": path, "kind": kind, "auth": auth,
                    "scope": entry.get("scope"), "basis": basis, "override": override, "local_policy": list(keys),
                    "issue": entry.get("issue")})
    return out


def analyze_routes(inputs: Inputs, cap: str, route_overrides: dict, issues: list, used: set,
                   is_core: bool = False, review: Review | None = None, dead: dict | None = None,
                   extra_ops: list | None = None, new_routes: list | None = None, moved: dict | None = None):
    """Return (routes for the manifest, per-operation details).

    Auth class and scope (A4 revision 2): a route the legacy middleware lets
    through without a user credential, whose handler checks no user scope, is
    `auth: none`; otherwise its scope is the larger of the middleware's and the
    handler's. Overrides may set `scope` or `"auth": "none"` with a reason.
    Operations in `dead` (declared dead handlers) are left out.
    """
    details = []
    dead = dead or {}
    for op in cap_operations(inputs, cap) + list(extra_ops or []):
        key = f"{op['method']} {op['path']}"
        if key in dead:
            if key in route_overrides:
                raise GenError(f"{cap}/overrides.json: routes[{key!r}] overrides a declared dead handler")
            continue
        if key in (moved or {}):
            if key in route_overrides:
                raise GenError(f"{cap}/overrides.json: routes[{key!r}] overrides an operation moved to the core "
                               "(core_routes); set its route fields in core/overrides.json routes")
            continue
        h = Handler(inputs, op["file"], op["line"], op["handler"])
        path, notes, path_issues = normalize_path(op["path"], h.converters(op["path"]))
        if path_issues and review is not None:
            entry = review.take("mid_path", key, "; ".join(path_issues))
            if entry is not None:
                if entry.get("template") != path:
                    raise GenError(f"{cap}/overrides.json: reviewed.mid_path[{key!r}].template "
                                   f"{entry.get('template')!r} differs from the generated template {path!r}; the "
                                   "route path is generated from A3 and cannot change here")
                notes = notes + [f"reviewed mid-path finding: {entry['decision']}"]
                path_issues = []
        issues += [f"`{key}`: {i}" for i in path_issues]
        issues += [f"`{key}`: scope argument {a} not resolved to a scope constant" for a in h.unresolved_args]
        mw_exempt = inputs.middleware.exempt(op["method"], op["path"])
        mw_scope = inputs.middleware.scope(op["method"], op["path"])
        basis = []
        scope, auth = None, "required"
        if mw_scope not in SCOPE_RANK:
            basis.append(f"middleware: custom scope `{mw_scope}`")
            mw_scope = None
        candidates = set(h.scopes)
        if mw_exempt:
            basis.append(f"middleware: {mw_exempt}")
        elif mw_scope:
            candidates.add(mw_scope)
            basis.append(f"middleware: {mw_scope}")
        if h.scopes:
            basis.append("handler: " + "+".join(sorted(h.scopes, key=SCOPE_RANK.get))
                         + (f" ({'; '.join(h.scope_notes)})" if h.scope_notes else ""))
        guards = set(h.guards)
        if h.guards:
            basis.append("custom guard: " + ", ".join(sorted(guards)))
        if guards and guards <= ADDITIVE_GUARDS:
            notes = []
            if "_require_node_use" in guards:
                notes.append("_require_node_use conditional node-owner check")
            if "_require_legacy_receiver_mode" in guards:
                notes.append("_require_legacy_receiver_mode additive 409 receiver-mode constraint")
            basis.append("additive guard: " + "; ".join(notes)
                         + " (does not replace middleware/handler JWT scope)")
        if candidates and guards <= ADDITIVE_GUARDS:
            scope = max(candidates, key=SCOPE_RANK.get)
        if mw_exempt and not h.scopes:
            auth, scope = "none", None
        derived = "auth none" if auth == "none" else scope
        ov = route_overrides.get(key)
        if ov is not None:
            used.add(key)
            extra = sorted(set(ov) - ROUTE_OVERRIDE_KEYS)
            if extra:
                raise GenError(f"{cap}: overrides.routes[{key!r}] has unknown keys {extra}")
            if "scope" in ov and ov.get("auth") == "none":
                raise GenError(f"{cap}: overrides.routes[{key!r}] sets both scope and auth none")
            if "scope" in ov:
                if ov["scope"] not in SCOPE_RANK:
                    raise GenError(f"{cap}: overrides.routes[{key!r}].scope invalid")
                was = scope or ("auth none" if auth == "none" else None)
                if was is not None and ov["scope"] != was:
                    basis.append(f"override: {ov['scope']} (code says {was}): {ov.get('reason', 'no reason given')}")
                elif was is not None:
                    basis.append(f"override: {ov['scope']} (the code gives the same; redundant): "
                                 f"{ov.get('reason', 'no reason given')}")
                else:
                    basis.append(f"override: {ov['scope']}: {ov.get('reason', 'no reason given')}")
                scope, auth = ov["scope"], "required"
            elif ov.get("auth") == "none":
                if auth != "none":
                    basis.append(f"override: auth none (code says {scope}): {ov.get('reason', 'no reason given')}")
                else:
                    basis.append(f"override: auth none: {ov.get('reason', 'no reason given')}")
                scope, auth = None, "none"
            elif "auth" in ov:
                raise GenError(f"{cap}: overrides.routes[{key!r}].auth must be \"none\"")
        ov_fields = ov or {}
        if "principals" in ov_fields:
            pr = ov_fields["principals"]
            if (not isinstance(pr, list) or not pr or len(set(pr)) != len(pr)
                    or any(x not in PRINCIPAL_KINDS for x in pr)):
                raise GenError(f"{cap}: overrides.routes[{key!r}].principals must be a non-empty list of distinct "
                               f"{list(PRINCIPAL_KINDS)}")
            if auth == "none":
                raise GenError(f"{cap}: overrides.routes[{key!r}].principals is not allowed on an auth none route")
            basis.append("principals " + "+".join(pr) + (": edge accepts node credentials" if "node" in pr else ""))
        if "client_cert" in ov_fields:
            if ov_fields["client_cert"] not in CLIENT_CERT_MODES:
                raise GenError(f"{cap}: overrides.routes[{key!r}].client_cert must be one of {list(CLIENT_CERT_MODES)}")
            basis.append(f"client_cert {ov_fields['client_cert']}: edge forwards the verified TLS client certificate")
        if "max_message_bytes" in ov_fields:
            mmb = ov_fields["max_message_bytes"]
            if op["kind"] != "websocket":
                raise GenError(f"{cap}: overrides.routes[{key!r}].max_message_bytes is for websocket routes only")
            if not isinstance(mmb, int) or isinstance(mmb, bool) or not 1 <= mmb <= MAX_MESSAGE_BYTES:
                raise GenError(f"{cap}: overrides.routes[{key!r}].max_message_bytes must be 1 to {MAX_MESSAGE_BYTES}")
        if "credential" in ov_fields:
            basis.append(check_credential(f"{cap}: overrides.routes[{key!r}]", ov_fields["credential"], auth,
                                          op["kind"]) + ": the edge forwards it only as `context.credential`")
        if "forward" in ov_fields:
            basis.append(check_forward(f"{cap}: overrides.routes[{key!r}]", ov_fields["forward"], op["kind"]))
        if "browser_session" in ov_fields:
            basis.append(check_browser_session(f"{cap}: overrides.routes[{key!r}]", ov_fields["browser_session"],
                                               auth, op["kind"], [op["method"]]))
        if op.get("moved_from"):
            basis.append(f"moved from {op['moved_from']} ({op['moved_decision']}): {op['moved_reason']}")
        if auth == "required" and scope is None:
            issues.append(f"`{key}`: scope unresolved ({'; '.join(basis) or 'no guard found'}); "
                          "set it in overrides.json routes")
        # Under auth none the core strips credential headers, so a legacy check
        # of a node token or of the caller cannot run. Choosing auth none in
        # overrides does not settle that: only an explicit reviewed decision does.
        self_auth = []
        if auth == "none" and h.guards:
            self_auth.append(f"auth none, but the handler authenticates the caller itself "
                             f"({', '.join(sorted(set(h.guards)))}); the core strips credential headers on auth none "
                             "routes, so this check cannot run as is")
        if auth == "none" and not is_core and mw_exempt and mw_exempt.startswith(NODE_CREDENTIAL_EXEMPT):
            self_auth.append(f"legacy route authenticates a node credential ({mw_exempt}); under auth none "
                             "the core strips credential headers, so the capability needs the core node principal "
                             "(NODE-PRINCIPAL) and a route scope instead")
        if self_auth and "credential" in ov_fields:
            # Revision 5: the route declares the token the handler checks, so the edge
            # forwards it as context.credential instead of stripping it.
            basis.append("legacy self-authentication carried by the route credential (A4.5)")
            self_auth = []
        if self_auth and review is not None:
            entry = review.take("node_credential", key, "; ".join(self_auth))
            if entry is not None:
                basis.append(f"reviewed: {entry['decision']}")
                self_auth = []
        issues += [f"`{key}`: {i}" for i in self_auth]
        policy_keys = (ov or {}).get("local_policy", [])
        if not isinstance(policy_keys, list) or len(set(policy_keys)) != len(policy_keys):
            raise GenError(f"{cap}: overrides.routes[{key!r}].local_policy must be a list of distinct keys")
        if not PATH_RE.match(path):
            issues.append(f"`{key}`: path `{path}` does not match the A4 path-template pattern")
        if not h.found:
            issues.append(f"`{key}`: handler {op['handler']} not found at {op['file']}:{op['line']}")
        details.append({**op, "tpath": path, "notes": notes, "scope": scope, "auth": auth, "basis": basis, "h": h,
                        "override": ov or {}, "derived": derived, "local_policy": list(policy_keys)})
    groups = defaultdict(list)
    for d in details + list(new_routes or []):
        cls = "public" if d["auth"] == "none" else (d["scope"] or "unresolved")
        groups[(d["tpath"], d["kind"], cls)].append(d)
    routes = []
    for (path, kind, cls), ds in sorted(groups.items()):
        rid = route_id(path, "ws" if kind == "websocket" else cls)
        methods = sorted({d["method"] for d in ds}, key=HTTP_METHODS.index)
        route = {"id": rid, "path": path, "methods": methods}
        if cls == "public":
            route["auth"] = "none"
        else:
            route["scope"] = None if cls == "unresolved" else cls
        route["kind"] = kind
        route_fields = ROUTE_ABI11_FIELDS + ROUTE_ABI12_FIELDS + ROUTE_ABI14_FIELDS
        for field in ("timeout_ms", "max_body_bytes") + route_fields:
            vals = {json.dumps(d["override"][field], sort_keys=True) for d in ds if field in d["override"]}
            if len(vals) > 1:
                raise GenError(f"{cap}: route {rid} has conflicting {field} overrides")
            if field in route_fields and vals and len([d for d in ds if field in d["override"]]) != len(ds):
                raise GenError(f"{cap}: route {rid}: {field} must be set on every operation of the route "
                               f"({', '.join(d['method'] for d in ds)})")
            if vals:
                route[field] = json.loads(vals.pop())
        for d in ds:
            d["route_id"] = rid
        routes.append(route)
    ids = [r["id"] for r in routes]
    for dup in sorted({i for i in ids if ids.count(i) > 1}):
        # Distinct paths with the same slug (case-only differences, /metrics vs
        # /api/v1/metrics, {x} vs {x:path}): qualify each colliding ID with a path digest.
        for r in routes:
            if r["id"] == dup:
                tag = sha256_bytes(r["path"].encode())[:6]
                r["id"] = (dup[:57] + "." + tag) if len(dup) > 57 else f"{dup}.{tag}"
                for d in details + list(new_routes or []):
                    if d.get("route_id") == dup and d["tpath"] == r["path"]:
                        d["route_id"] = r["id"]
    ids = [r["id"] for r in routes]
    for dup in sorted({i for i in ids if ids.count(i) > 1}):
        issues.append(f"duplicate route id `{dup}`")
    for i, a in enumerate(routes):
        for b in routes[i + 1:]:
            if route_conflict(a, b):
                issues.append(f"routes `{a['id']}` and `{b['id']}` conflict (same shape `{a['path']}` vs "
                              f"`{b['path']}`, shared method {sorted(methods_of(a) & methods_of(b))})")
    return routes, details


def http_shapes(inputs: Inputs, details, http_overrides: dict, used: set, defs: dict):
    shapes = []
    for d in details:
        key = f"{d['method']} {d['path']}"
        oa = openapi_op(inputs, d["path"], d["method"])
        params = [{"name": p["name"], "in": p["in"], "required": bool(p.get("required")),
                   "schema": _rewrite_refs(p.get("schema", {}))} for p in oa.get("parameters", [])]
        req = None
        body = oa.get("requestBody", {}).get("content", {}).get("application/json", {}).get("schema")
        if body and not _generic(body):
            req = _rewrite_refs(body)
            _collect_refs(body, refs := set())
            for r in refs:
                defs.setdefault("openapi." + r, None)
        elif d["h"].body is not None:
            req = d["h"].body
        resp = None
        rs = oa.get("responses", {}).get("200", {}).get("content", {}).get("application/json", {}).get("schema")
        if rs and not _generic(rs):
            resp = _rewrite_refs(rs)
            _collect_refs(rs, refs := set())
            for r in refs:
                defs.setdefault("openapi." + r, None)
        elif d["h"].response is not None:
            resp = d["h"].response
        elif rs is not None:
            resp = {"type": "object"}
        errors = {str(k): sorted(v) for k, v in sorted(d["h"].errors.items())}
        if "422" in oa.get("responses", {}):
            errors.setdefault("422", ["request validation failed (FastAPI)"])
        ov = http_overrides.get(key)
        notes = []
        if ov is not None:
            used.add(key)
            req = ov.get("request", req)
            resp = ov.get("response", resp)
            if "errors" in ov:
                errors = ov["errors"]
            notes = ov.get("notes", [])
        base = f"http.{d['route_id']}.{d['method']}"
        if req is not None:
            defs[base + ".request"] = req
        if resp is not None:
            defs[base + ".response"] = resp
        shapes.append({"key": key, "detail": d, "params": params, "request": req is not None and base + ".request",
                       "response": resp is not None and base + ".response", "errors": errors, "notes": notes,
                       "summary": oa.get("description") or oa.get("summary") or ""})
    for name in [k for k, v in defs.items() if v is None]:
        comp = inputs.openapi.get("components", {}).get("schemas", {}).get(name[len("openapi."):])
        defs[name] = _rewrite_refs(comp) if comp is not None else {}
        _collect_refs(comp or {}, more := set())
        for r in more:
            if "openapi." + r not in defs:
                defs["openapi." + r] = None
    while any(v is None for v in defs.values()):
        for name in [k for k, v in defs.items() if v is None]:
            comp = inputs.openapi.get("components", {}).get("schemas", {}).get(name[len("openapi."):], {})
            defs[name] = _rewrite_refs(comp)
            _collect_refs(comp, more := set())
            for r in more:
                defs.setdefault("openapi." + r, None)
    return shapes


def core_topic_map(core_ov: dict) -> dict:
    out = {}
    for t in core_ov.get("topics", []):
        for legacy in t.get("legacy", []):
            out[legacy] = t["topic"]
    return out


def core_operation_minors(core_ov: dict) -> dict:
    """Core operation -> the contract minor in which it got its current form (default 0)."""
    return {m: int(spec.get("minor", 0)) for m, spec in core_ov.get("operations", {}).items()}


def core_minor(core_ov: dict) -> int:
    """Minor of org.ozma.controller.core: the newest operation, extension point or decision."""
    items = list(core_ov.get("operations", {}).values()) + core_ov.get("extension_points", []) \
        + core_ov.get("decisions", [])
    return max([int(x.get("minor", 0)) for x in items] + [0])


def core_decision_ids(core_ov: dict) -> set:
    return {d["id"] for d in core_ov.get("decisions", [])} | {t["id"] for t in core_ov.get("todo", [])}


def core_legacy_ops(core_ov: dict) -> dict:
    """Legacy symbol -> core operation names, from core/overrides.json."""
    out = {}
    for method, spec in core_ov.get("operations", {}).items():
        for sym in spec.get("legacy", []):
            out.setdefault(sym, []).append(method)
    return out


def core_subscriptions(legacy: str, symbol: str, topic_core: dict) -> list[str]:
    """Core topics a legacy subscription becomes. A legacy pattern (`*`, `node.*`)
    becomes the same wildcard under org.ozma.controller.core.; a concrete legacy
    topic the pattern caught that maps outside it (node.switched -> focus.changed)
    is added exactly. A2 records the pattern in `topic` or in `symbol`."""
    if "*" in symbol and "*" not in legacy:
        legacy, symbol = symbol, legacy
    if "*" not in legacy:
        name = topic_core.get(legacy)
        return [name] if name else []
    pattern = topic_name(CORE, legacy)
    out = [pattern]
    concrete = topic_core.get(symbol)
    if concrete and not (concrete.startswith(pattern[:-1]) and len(concrete) > len(pattern) - 1):
        out.append(concrete)
    return out


def legacy_list(spec: dict) -> list[str]:
    legacy = spec.get("legacy", [])
    return [legacy] if isinstance(legacy, str) and legacy else list(legacy or [])


def provider_legacy_map(rpc_ov: dict) -> dict:
    out = {}
    for method, spec in rpc_ov.items():
        for sym in legacy_list(spec):
            out[sym] = method
    return out


def edge_symbol(e: dict) -> str:
    return e.get("symbol") or e["proposed"].split("#", 1)[-1]


def required_methods(out_dir: Path, cap: str, dep: str, consumed: list, core_ov: dict) -> tuple[set, set]:
    """(methods, unmapped symbols) of `dep` that `cap` calls, from A2 rpc and
    shared-state edges; imports from the core add the operations its
    `imports` table names."""
    known, unknown = set(), set()
    if dep == CORE:
        ops = core_legacy_ops(core_ov)
        decisions = core_ov.get("unmapped", {})
        imports = core_ov.get("imports", {})
        names = set(core_ov.get("operations", {}))
    else:
        dov, _ = load_overrides(out_dir, dep)
        ops = {k: [v] for k, v in provider_legacy_map(dov.get("rpc", {})).items()}
        decisions = dov.get("rpc_decisions", {})
        imports, names = {}, set(dov.get("rpc", {}))
    for e in consumed:
        if e["producer"] != dep:
            continue
        if e["kind"] in ("rpc", "shared-state"):
            sym = edge_symbol(e)
            if sym in ops:
                known |= set(ops[sym])
            elif dep == CORE:
                unknown.add(sym)
            elif sym in decisions:
                continue          # the provider recorded it as not an operation
            elif "<" in sym:
                unknown.add(sym)
            else:
                known.add(wire_method(sym))
        elif e["kind"] == "import" and dep == CORE:
            module = (e.get("proposed") or "").split("#", 1)[-1].split(".", 1)[0]
            known |= {m for m in re.findall(r"`([a-z0-9_.-]+)`", imports.get(module, "")) if m in names}
    return known, unknown


def graph_edges(inputs: Inputs, cap: str):
    produced = [e for e in inputs.graph["edges"] if e["producer"] == cap and e["consumer"] != cap]
    consumed = [e for e in inputs.graph["edges"] if e["consumer"] == cap and e["producer"] != cap]
    return produced, consumed


def published_topics(inputs: Inputs, cap: str) -> list[tuple[str, list[dict]]]:
    out = []
    for topic, producers in sorted(inputs.graph["topics"].items()):
        mine = [p for p in producers if p["capability"] == cap]
        if mine:
            out.append((topic, mine))
    return out


def resource_candidates(inputs: Inputs, cap: str) -> list[str]:
    """Hints for resources, from the capability's modules. Reviewed into overrides.json."""
    hints = set()
    for module in inputs.capmap["modules_by_capability"].get(cap, []):
        path = CONTROLLER / (module.replace(".", "/") + ".py")
        if not path.exists():
            continue
        src, tree = inputs.parse(path)
        for n in ast.walk(tree):
            if isinstance(n, ast.Constant) and isinstance(n.value, str):
                v = n.value
                if v.startswith("/var/lib/ozma") or re.fullmatch(r"[a-z0-9_]+_data", v) or \
                        re.fullmatch(r"[a-z0-9_.-]+\.(json|db|sqlite)", v):
                    hints.add(f"storage `{v}` ({module})")
                if re.fullmatch(r"_[a-z0-9-]+\._(tcp|udp)\.local\.", v):
                    hints.add(f"mDNS service `{v}` ({module})")
            if isinstance(n, ast.arg) and n.arg == "port":
                hints.add(f"port parameter in {module}")
            if isinstance(n, ast.Attribute) and n.attr in ("derive_subkey", "get_secret", "key_store"):
                hints.add(f"secret use `{n.attr}` ({module})")
    return sorted(hints)


def entrypoint_for(inputs: Inputs, cap: str, details) -> str:
    counts = defaultdict(int)
    for path, entry in inputs.ownership["paths"].items():
        if entry["owner"] == cap:
            for op in entry["operations"]:
                for m in op.get("modules", []):
                    if m in inputs.capmap["modules_by_capability"].get(cap, []):
                        counts[m] += 1
    if not counts:
        return "controller.api:build_app"
    module = sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))[0][0]
    path = CONTROLLER / (module.replace(".", "/") + ".py")
    cls = None
    if path.exists():
        _, tree = inputs.parse(path)
        classes = [(sum(isinstance(b, (ast.FunctionDef, ast.AsyncFunctionDef)) for b in n.body), n.name)
                   for n in tree.body if isinstance(n, ast.ClassDef)]
        preferred = [c for c in classes if re.search(r"(Service|Manager|Engine|Router|Monitor|Bridge)$", c[1])]
        pick = sorted(preferred or classes, key=lambda c: (-c[0], c[1]))
        cls = pick[0][1] if pick else None
    return f"controller.{module}" + (f":{cls}" if cls else "")


def abi_manifest_features(manifest: dict) -> list[str]:
    """The ABI 1.1 manifest fields a manifest uses (revision 4), as
    tools/controller_capability.py abi_manifest_features."""
    used = []
    for route in manifest["routes"]:
        for field in ROUTE_ABI11_FIELDS:
            if field in route:
                used.append(f"route `{route['id']}` {field}")
        if route["path"].endswith("/"):
            used.append(f"route `{route['id']}` trailing-slash template")
    for i, a in enumerate(manifest["routes"]):
        for b in manifest["routes"][i + 1:]:
            if shape(a["path"]) == shape(b["path"]) and methods_of(a) & methods_of(b) and a["kind"] != b["kind"]:
                used.append(f"routes `{a['id']}` and `{b['id']}` share a template as http and websocket")
    for lease in manifest.get("resources", []):
        if lease["kind"] in HOST_LEASE_KINDS:
            used.append(f"{lease['kind']} lease `{lease['id']}`")
        if "overlap" in lease:
            used.append(f"lease `{lease['id']}` overlap {lease['overlap']}")
    if manifest.get("host_routes"):
        used.append("host_routes")
    for field in ("ping_interval_ms", "ping_timeout_ms"):
        if field in manifest.get("lifecycle", {}):
            used.append(f"lifecycle {field}")
    return used


def abi12_manifest_features(manifest: dict) -> list[str]:
    """The ABI 1.2 manifest fields a manifest uses (revision 5), as
    tools/controller_capability.py abi12_manifest_features."""
    used = []
    for route in manifest["routes"]:
        for field in ROUTE_ABI12_FIELDS:
            if field in route:
                used.append(f"route `{route['id']}` {field}")
    for lease in manifest.get("resources", []):
        if "cidr" in lease.get("egress", {}):
            used.append(f"lease `{lease['id']}` egress range")
    return used


def abi13_manifest_features(manifest: dict) -> list[str]:
    """The ABI 1.3 manifest fields a manifest uses (revision 6), as
    tools/controller_capability.py abi13_manifest_features: route forward.pass_typed."""
    return [f"route `{route['id']}` forward pass_typed" for route in manifest["routes"]
            if "pass_typed" in route.get("forward", {})]


# Fault values of org.ozma.capability-wire/1 and the ABI 1.3 fault code grammar (revision 6, *Fault codes*).
def abi14_manifest_features(manifest: dict) -> list[str]:
    """The ABI 1.4 manifest fields a manifest uses (revision 7), as
    tools/controller_capability.py abi14_manifest_features: route browser_session."""
    return [f"route `{route['id']}` browser_session" for route in manifest["routes"] if "browser_session" in route]


def abi15_manifest_features(manifest: dict) -> list[str]:
    """The ABI 1.5 manifest fields a manifest uses (revision 8), as
    tools/controller_capability.py abi15_manifest_features: route forward.content_types
    and objects (per-object permissions)."""
    used = [f"route `{route['id']}` forward content_types" for route in manifest["routes"]
            if "content_types" in route.get("forward", {})]
    if manifest.get("objects"):
        used.append("`objects` (" + ", ".join(f"`{o['type']}`" for o in manifest["objects"]) + ")")
    return used


def abi16_manifest_features(manifest: dict) -> list[str]:
    """The ABI 1.6 route feature (revision 9, A4.9): ordered
    `context.credentials`. Only a route whose actual `credential.sources`
    declaration lists more than one source needs ABI 1.6; a single-source
    route keeps the ABI 1.2 singular `context.credential` behavior and does
    not raise the ABI floor. Missing or malformed declarations contribute
    nothing here, so callers that require ABI 1.6 fail closed on an empty
    result."""
    used = []
    for route in manifest.get("routes", []):
        cred = route.get("credential")
        if (not isinstance(cred, dict) or not isinstance(cred.get("kind"), str)
                or not CREDENTIAL_KIND_RE.match(cred["kind"])):
            continue
        sources = cred.get("sources")
        if not isinstance(sources, list) or len(sources) <= 1:
            continue
        if not all(isinstance(src, dict) and isinstance(src.get("in"), str)
                   and isinstance(src.get("name"), str) for src in sources):
            continue
        used.append(
            f"route `{route['id']}` ordered credentials `{cred.get('kind')}` ("
            + ", ".join(f"{src['in']} `{src['name']}`" for src in sources) + ")"
        )
    return used


OBJECT_TYPE_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}\Z")
OBJECT_ACTION_RE = re.compile(r"^[a-z][a-z0-9_]{0,31}\Z")


def check_objects(cap: str, objects) -> None:
    """Validate manifest `objects` from overrides (revision 8 *Object permissions*), as
    tools/controller_capability.py check_objects."""
    where = f"{cap}/overrides.json: manifest.objects"
    if not isinstance(objects, list) or not 1 <= len(objects) <= 32:
        raise GenError(f"{where} must list 1 to 32 object types")
    seen = set()
    for o in objects:
        if not isinstance(o, dict) or set(o) - {"type", "actions", "description"} or not {"type", "actions"} <= set(o):
            raise GenError(f"{where} entries are {{type, actions, description?}}")
        if not isinstance(o["type"], str) or not OBJECT_TYPE_RE.match(o["type"]) or o["type"] in seen:
            raise GenError(f"{where} type {o['type']!r} is invalid or repeated")
        seen.add(o["type"])
        acts = o["actions"]
        if (not isinstance(acts, list) or not 1 <= len(acts) <= 16 or len(set(map(str, acts))) != len(acts)
                or any(not isinstance(a, str) or not OBJECT_ACTION_RE.match(a) for a in acts) or "read" not in acts):
            raise GenError(f"{where} type {o['type']}: 1 to 16 distinct action names including read")


FAULTS = ("invalid_request", "denied", "not_found", "conflict", "resource_exhausted", "unsupported",
          "backend_unavailable", "unavailable", "uncertain")
FAULT_CODE_RE = re.compile(r"[a-z0-9_.]{1,64}")


def check_faults(where: str, faults) -> list[dict]:
    """Validate an rpc method's documented fault list `[{fault, code?, when}]`.
    A `code` (ABI 1.3) is sent beside `Err` on a 1.3 connection only."""
    if not isinstance(faults, list) or not faults:
        raise GenError(f"{where}.faults must be a non-empty list of {{fault, code?, when}}")
    seen = set()
    for f in faults:
        if not isinstance(f, dict) or set(f) - {"fault", "code", "when"} or not {"fault", "when"} <= set(f):
            raise GenError(f"{where}.faults entries are {{fault, code?, when}}")
        if f["fault"] not in FAULTS:
            raise GenError(f"{where}.faults: {f['fault']!r} is not a wire fault ({', '.join(FAULTS)})")
        if "code" in f and (not isinstance(f["code"], str) or not FAULT_CODE_RE.fullmatch(f["code"])):
            raise GenError(f"{where}.faults: code {f.get('code')!r} must be 1 to 64 characters of [a-z0-9_.]")
        if not str(f["when"]).strip():
            raise GenError(f"{where}.faults: each entry needs `when`")
        key = (f["fault"], f.get("code"))
        if key in seen:
            raise GenError(f"{where}.faults: {key} is listed twice")
        seen.add(key)
    return faults


def check_egress(cap: str, lease: dict):
    """An egress range (ABI 1.2): CIDR with host bits zero, one to sixteen ports or
    non-empty inclusive ranges within 1..65535."""
    import ipaddress
    egress = lease.get("egress", {})
    if "cidr" not in egress:
        return
    where = f"{cap}/overrides.json: lease {lease['id']} egress"
    if set(egress) != {"protocol", "cidr", "ports"} or egress["protocol"] not in ("tcp", "udp", "http", "https"):
        raise GenError(f"{where}: a range is {{protocol, cidr, ports}}")
    try:
        ipaddress.ip_network(egress["cidr"], strict=True)
    except ValueError as error:
        raise GenError(f"{where}: cidr {egress['cidr']!r}: {error}") from None
    ports = egress["ports"]
    if not isinstance(ports, list) or not 1 <= len(ports) <= 16:
        raise GenError(f"{where}: ports lists one to sixteen ports or ranges")
    for port in ports:
        lo, hi = (port, port) if isinstance(port, int) else (port.get("from"), port.get("to"))
        if not (isinstance(lo, int) and isinstance(hi, int) and 1 <= lo <= hi <= 65535):
            raise GenError(f"{where}: port {port!r} is not a port or a non-empty range in 1..65535")


def stream_modes(out_dir: Path, dep: str, core_ov: dict) -> dict:
    """method -> {"streamed"|"response_stream": mode} of a provider's streamed rpc methods."""
    if dep == CORE:
        specs = core_ov.get("operations", {})
    else:
        specs = load_overrides(out_dir, dep)[0].get("rpc", {})
    return {m: {f: spec[f] for f in ("streamed", "response_stream") if f in spec}
            for m, spec in specs.items() if "streamed" in spec or "response_stream" in spec}


# ---------------------------------------------------------------------------
# Shared libraries, route precedence, inventory snapshots and fixtures
# ---------------------------------------------------------------------------

def all_libraries(inputs: Inputs, out_dir: Path) -> list[dict]:
    """Every `libraries` record of every capability's overrides.json, with its
    owner (the declaring capability) set. Validated here, once per run."""
    cache = inputs.__dict__.setdefault("_libraries", {})
    if out_dir in cache:
        return cache[out_dir]
    out, names = [], set()
    for owner in sorted(inputs.capabilities):
        for lib in load_overrides(out_dir, owner)[0].get("libraries", []):
            where = f"{owner}/overrides.json: libraries[{lib.get('name')!r}]"
            if not isinstance(lib, dict) or set(lib) - LIBRARY_KEYS or not {"name", "consumers", "api"} <= set(lib):
                raise GenError(f"{where}: keys are {sorted(LIBRARY_KEYS)}; name, consumers and api are required")
            if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,63}", lib["name"]) or lib["name"] in names:
                raise GenError(f"{where}: name must be a unique crate-style name")
            names.add(lib["name"])
            consumers = lib["consumers"]
            if (not isinstance(consumers, list) or owner not in consumers or len(set(consumers)) != len(consumers)
                    or any(c not in inputs.capabilities for c in consumers)):
                raise GenError(f"{where}: consumers must be distinct A3 capabilities and include the owner {owner}")
            api = lib["api"]
            if not isinstance(api, dict) or not api or any(not isinstance(v, list) or not v for v in api.values()):
                raise GenError(f"{where}: api maps each Python module to the symbols the library keeps")
            for e in lib.get("replaces", []):
                if (not isinstance(e, dict) or set(e) != {"consumer", "provider", "reason"}
                        or e["consumer"] not in consumers or e["provider"] not in consumers
                        or not str(e["reason"]).strip()):
                    raise GenError(f"{where}: replaces entries are {{consumer, provider, reason}} between consumers")
            out.append(dict(lib, owner=owner))
    cache[out_dir] = out
    return out


def _module_path(module: str) -> Path | None:
    for p in (CONTROLLER / (module.replace(".", "/") + ".py"), CONTROLLER / module.replace(".", "/") / "__init__.py"):
        if p.exists():
            return p
    return None


def library_api(inputs: Inputs, lib: dict) -> list[dict]:
    """The Python API surface a library keeps, read from the source (AST): one
    row per symbol with its signature, class fields and methods. A symbol that
    no longer exists is an error, so the record cannot drift from the code."""
    rows = []
    for module, symbols in sorted(lib["api"].items()):
        path = _module_path(module)
        if path is None:
            raise GenError(f"libraries[{lib['name']!r}]: module {module} not found under controller/")
        _, tree = inputs.parse(path)
        defs = {n.name: n for n in tree.body if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef))}
        for name in symbols:
            node = defs.get(name)
            if node is None:
                raise GenError(f"libraries[{lib['name']!r}]: {module}.{name} is not a top-level definition")
            loc = f"{rel(path)}:{node.lineno}"
            if isinstance(node, ast.ClassDef):
                bases = ", ".join(ast.unparse(b) for b in node.bases)
                decos = "".join(f"@{ast.unparse(d)} " for d in node.decorator_list)
                fields = [f"{ast.unparse(m.target)}: {ast.unparse(m.annotation)}" for m in node.body
                          if isinstance(m, ast.AnnAssign)]
                members = [m.targets[0].id for m in node.body if isinstance(m, ast.Assign)
                           and len(m.targets) == 1 and isinstance(m.targets[0], ast.Name)]
                methods = [m.name for m in node.body if isinstance(m, (ast.FunctionDef, ast.AsyncFunctionDef))
                           and not (m.name.startswith("_") and m.name != "__post_init__")]
                sig = f"{decos}class {name}" + (f"({bases})" if bases else "")
                detail = "; ".join(x for x in (
                    ("fields " + ", ".join(fields)) if fields else "",
                    ("members " + ", ".join(members)) if members else "",
                    ("methods " + ", ".join(methods)) if methods else "") if x)
            else:
                prefix = "async def" if isinstance(node, ast.AsyncFunctionDef) else "def"
                sig = f"{prefix} {name}({ast.unparse(node.args)})" + (
                    f" -> {ast.unparse(node.returns)}" if node.returns is not None else "")
                detail = ""
            rows.append({"module": module, "name": name, "signature": sig, "detail": detail, "location": loc})
    return rows


def _handler_imports(inputs: Inputs, file: str, line: int, name: str) -> list[tuple[str, list[str], int]]:
    """(module, names, line) of `from X import ...` statements inside one handler."""
    h = Handler(inputs, file, line, name)
    if not h.found:
        return []
    _, tree = inputs.parse(REPO / file)
    fn, _ = Handler._find(tree, line, name.rsplit(":", 1)[-1].rsplit(".", 1)[-1])
    out = []
    for n in ast.walk(fn):
        if isinstance(n, ast.ImportFrom) and n.module:
            out.append((n.module.removeprefix("controller."), [a.name for a in n.names], n.lineno))
    return out


def library_edge_evidence(inputs: Inputs, cap: str, dep: str, lib: dict, consumed: list) -> tuple[list, list]:
    """Check that every A3 reason for `cap` -> `dep` is a use of the library's API.
    Returns (evidence rows, issues). A2 edges must be imports of listed symbols;
    A1 route edges are resolved through the handler's own imports."""
    api = {m: set(s) for m, s in lib["api"].items()}
    rows, issues = [], []
    for e in sorted(consumed, key=lambda e: e["source"]):
        if e["producer"] != dep:
            continue
        syms = edge_symbol(e).split(",")
        module = e.get("producer_module") or ""
        ok = e["kind"] == "import" and module in api and set(syms) <= api[module]
        rows.append((f"A2 {e['kind']}", e["source"], f"{module}: {', '.join(syms)}", ok))
        if not ok:
            issues.append(f"library `{lib['name']}` replaces `{cap}` -> `{dep}`, but A2 edge {e['kind']} "
                          f"`{module}.{edge_symbol(e)}` ({e['source']}) is not an import of its API")
    dep_modules = set(inputs.capmap["modules_by_capability"].get(dep, []))
    for op in cap_operations(inputs, cap):
        if op["source"] not in ("pinned", "working-tree-only", "working-tree"):
            continue
        entry = inputs.ownership["paths"].get(op["path"], {})
        mods = {m for o in entry.get("operations", []) if o["method"].upper() == op["method"]
                for m in o.get("modules", []) if m in dep_modules}
        if not mods:
            continue
        imports = [(m, names, ln) for m, names, ln in _handler_imports(inputs, op["file"], op["line"], op["handler"])
                   if m.lstrip(".") in api or any(m.lstrip(".").startswith(x + ".") or m.lstrip(".") == x
                                                  for x in mods)]
        used = [(m.lstrip("."), names, ln) for m, names, ln in imports]
        ok = bool(used) and all(m in api and set(names) <= api[m] for m, names, _ in used)
        what = "; ".join(f"{m}: {', '.join(names)} (line {ln})" for m, names, ln in used) or "no import found"
        rows.append(("A1 route", f"{op['method']} {op['path']} ({op['file']}:{op['line']})",
                     f"module {', '.join(sorted(mods))} -> {what}", ok))
        if not ok:
            issues.append(f"library `{lib['name']}` replaces `{cap}` -> `{dep}`, but route `{op['method']} "
                          f"{op['path']}` reaches {', '.join(sorted(mods))} outside the library API ({what})")
    return rows, issues


PRECEDENCE_RANK = {"static": 2, "param": 1, "tail": 0}


def precedence_pairs(details) -> list[dict]:
    """Templates of one capability that match a common path with different shapes
    (a static segment against a parameter, or either against a tail), for one
    method and kind. A4 dispatches by precedence; FastAPI by registration order.
    Within one module, registration order is definition order."""
    out = []
    for a in details:
        for b in details:
            if a is b or a["method"] != b["method"] or a["kind"] != b["kind"] or shape(a["tpath"]) == shape(b["tpath"]):
                continue
            if not overlaps(a["tpath"], b["tpath"]):
                continue
            ta, tb = template(a["tpath"]), template(b["tpath"])
            k = next((i for i, (x, y) in enumerate(zip(ta, tb)) if x != y and (x[0] != y[0] or x[0] == "static")),
                     None)
            if k is None or PRECEDENCE_RANK[ta[k][0]] <= PRECEDENCE_RANK[tb[k][0]]:
                continue
            if a["file"] != b["file"]:
                legacy = "undetermined"
            elif a["line"] == b["line"] and a["handler"] == b["handler"]:
                legacy = "same handler"
            else:
                legacy = "agrees" if a["line"] < b["line"] else "disagrees"
            out.append({"method": a["method"], "winner": a, "loser": b, "segment": k + 1, "legacy": legacy})
    return sorted(out, key=lambda p: (p["winner"]["tpath"], p["loser"]["tpath"], p["method"]))


def inventory_doc(inputs: Inputs, cap: str, ov: dict) -> dict:
    """The A3 route snapshot of `cap` in its reviewer's format (media Codex's
    media-inventory/1): owned paths, compatibility handlers in neither OpenAPI
    document, the paths of the capabilities it depended on and module lists."""
    spec = ov.get("inventory", {})
    date = spec.get("captured_utc_date")
    if not isinstance(date, str) or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", date):
        raise GenError(f"{cap}/overrides.json: inventory.captured_utc_date (YYYY-MM-DD) is required")
    deps = spec.get("dependency_capabilities", [])
    for d in deps:
        if not isinstance(d, dict) or set(d) != {"capability", "prefix", "modules_key"} \
                or d["capability"] not in inputs.capabilities:
            raise GenError(f"{cap}/overrides.json: inventory.dependency_capabilities entries are "
                           "{capability, prefix, modules_key}")
    def paths(owner):
        return [{"path": p, **{k: e[k] for k in ("methods", "spec", "location", "handler", "modules")}}
                for p, e in sorted(inputs.ownership["paths"].items()) if e["owner"] == owner]

    handlers = [{k: h[k] for k in ("path", "method", "handler", "location")}
                for h in inputs.ownership.get("handlers_not_in_openapi", []) if h["owner"] == cap]
    doc = {
        "schema": INVENTORY_CAPS[cap],
        "captured_utc_date": date,
        "source": "docs/controller-migration/ownership-map.json; generated by A3 working-tree inventory",
        "a3_controller_inventory_sha256": inputs.inventory_sha256,
        "a3_openapi_working_tree_sha256": inputs.capmap["inventory"]["openapi_working_tree_sha256"],
        f"{cap}_owned_path_count": len(paths(cap)),
        f"{cap}_owned_paths": paths(cap),
        "jellyfin_compat_handlers_missing_from_both_openapi_specs": handlers,
        "jellyfin_compat_missing_handler_count": len(handlers),
    }
    for dep in deps:
        doc[f"{dep['prefix']}_dependency_path_count"] = len(paths(dep["capability"]))
        doc[f"{dep['prefix']}_dependency_paths"] = paths(dep["capability"])
    doc[f"{cap}_modules"] = list(inputs.capmap["modules_by_capability"].get(cap, []))
    for dep in deps:
        doc[dep["modules_key"]] = list(inputs.capmap["modules_by_capability"].get(dep["capability"], []))
    doc["snapshot_sha256"] = sha256_bytes(json.dumps(doc, sort_keys=True, separators=(",", ":")).encode())
    return doc


def fixture_rows(out_dir: Path, cap: str) -> tuple[dict | None, list[dict]]:
    """Copied fixtures recorded in <cap>/fixtures/PROVENANCE.json; each copy must
    still have its recorded digest."""
    for base in (out_dir, CAPS_DIR):
        p = base / cap / "fixtures" / FIXTURE_PROVENANCE
        if p.exists():
            prov = json.loads(p.read_text())
            rows = []
            for f in prov.get("files", []):
                copy_path = p.parent / f["copy"]
                if not copy_path.exists() or sha256_file(copy_path) != f["sha256"]:
                    raise GenError(f"{cap}/fixtures/{f['copy']}: missing or differs from {FIXTURE_PROVENANCE}")
                rows.append(f)
            return prov, rows
    return None, []


def req_ov_keys(ov: dict) -> set:
    return set(ov.get("requires_methods", {}))


PORT_STATUSES = ("impl", "in-progress")
PORT_BRANCH_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/-]{0,127}$")
PORT_COMMIT_RE = re.compile(r"^[0-9a-f]{7,40}$")


def check_port(cap: str, port) -> dict | None:
    """Validate `port` (GEN-8): the R-x port's branch and head commit, recorded by
    hand from the port's worktree (`git -C <worktree> log -1 --format=%h`), and its
    state in the plan DAG: `impl` (R-x.impl delivered) or `in-progress`."""
    if port is None:
        return None
    if not isinstance(port, dict) or set(port) != {"branch", "commit", "status"}:
        raise GenError(f"{cap}/overrides.json: port must be exactly {{branch, commit, status}}")
    if not isinstance(port["branch"], str) or not PORT_BRANCH_RE.match(port["branch"]):
        raise GenError(f"{cap}/overrides.json: port.branch {port['branch']!r} is not a branch name")
    if not isinstance(port["commit"], str) or not PORT_COMMIT_RE.match(port["commit"]):
        raise GenError(f"{cap}/overrides.json: port.commit {port['commit']!r} is not an abbreviated commit")
    if port["status"] not in PORT_STATUSES:
        raise GenError(f"{cap}/overrides.json: port.status must be one of {list(PORT_STATUSES)}")
    return dict(port)


def build_capability(inputs: Inputs, cap: str, out_dir: Path, *, media_abi16_candidate: bool = False) -> dict:
    if media_abi16_candidate and cap != "media":
        raise GenError("--media-abi16-candidate supports only --cap media")
    ov, ov_sha = load_overrides(out_dir, cap)
    core_ov, _ = load_overrides(out_dir, CORE)
    known_keys = {"$comment", "manifest", "routes", "http", "rpc", "rpc_decisions", "events", "requires_remove",
                  "requires_methods", "defs", "notes", "resource_notes", "reasons", "sections", "open_issues",
                  "reviewed", "dead_routes", "abi_1_1", "overlap_reasons", "dropped_edges", "resolved_issues",
                  "libraries", "precedence", "inventory", "core_routes", "new_routes", "port", "requires_add"}
    unknown = sorted(set(ov) - known_keys)
    if unknown:
        raise GenError(f"{cap}/overrides.json: unknown keys {unknown}")
    for dep, spec in ov.get("requires_methods", {}).items():
        methods = spec.get("methods") if isinstance(spec, dict) else None
        if not isinstance(methods, list) or not methods:
            raise GenError(f"{cap}/overrides.json: requires_methods[{dep!r}].methods must be a non-empty list "
                           "(an empty list would allow no call; drop the entry to allow every method)")
    open_ids = [i["id"] for i in ov.get("open_issues", [])]
    if len(open_ids) != len(set(open_ids)):
        raise GenError(f"{cap}/overrides.json: duplicate open issue IDs")
    resolved = ov.get("resolved_issues", [])
    for i in resolved:
        if not isinstance(i, dict) or set(i) != {"id", "text", "resolution"} or not str(i["resolution"]).strip():
            raise GenError(f"{cap}/overrides.json: resolved_issues entries need exactly id, text and resolution")
    resolved_ids = [i["id"] for i in resolved]
    if len(resolved_ids) != len(set(resolved_ids)) or set(resolved_ids) & set(open_ids):
        raise GenError(f"{cap}/overrides.json: a resolved issue ID is repeated or also open")
    port = check_port(cap, ov.get("port"))
    abi_ov = ov.get("abi_1_1")
    if abi_ov is not None and (not isinstance(abi_ov, dict) or set(abi_ov) != {"reason"}
                               or not str(abi_ov["reason"]).strip()):
        raise GenError(f"{cap}/overrides.json: abi_1_1 must be {{\"reason\": \"...\"}}")
    review = Review(cap, ov.get("reviewed", {}), set(open_ids) | set(resolved_ids) | core_decision_ids(core_ov))
    dead = dead_routes_of(inputs, cap, ov.get("dead_routes", {}))
    core_moved = core_routes_of(inputs, cap, ov.get("core_routes", {}))
    if set(core_moved) & set(dead):
        raise GenError(f"{cap}/overrides.json: operations both dead and moved to the core: "
                       f"{sorted(set(core_moved) & set(dead))}")
    new_details = new_routes_of(inputs, cap, ov.get("new_routes", {}), core_ov.get("local_policy", {}))
    issues: list[str] = []
    used_routes, used_http = set(), set()
    routes, details = analyze_routes(inputs, cap, ov.get("routes", {}), issues, used_routes, review=review,
                                     dead=dead, new_routes=new_details, moved=core_moved)
    for key in ov.get("http", {}):
        if key in dead:
            raise GenError(f"{cap}/overrides.json: http[{key!r}] describes a declared dead handler")
        if key in core_moved:
            raise GenError(f"{cap}/overrides.json: http[{key!r}] describes an operation moved to the core")
    defs: dict = {}
    shapes = http_shapes(inputs, details, ov.get("http", {}), used_http, defs)

    # requires: the A3 dependency table, minus reviewed removals.
    deps = inputs.capmap["dependencies"].get(cap, {})
    removed = ov.get("requires_remove", {})
    for dep in removed:
        if dep not in deps:
            raise GenError(f"{cap}/overrides.json: requires_remove names {dep}, not in the A3 dependency table")
    req_deps = [CORE] + [d for d in sorted(deps) if d not in removed]
    # requires_add (GEN-8): a requirement the A3 table lacks because legacy reached the
    # provider's state without a recorded edge, with the reason (and requires_methods).
    added = ov.get("requires_add", {})
    if not isinstance(added, dict):
        raise GenError(f"{cap}/overrides.json: requires_add must map capability IDs to reasons")
    for dep, reason in sorted(added.items()):
        if dep in (CORE, cap) or dep not in inputs.capabilities or dep in deps:
            raise GenError(f"{cap}/overrides.json: requires_add names {dep!r}, which is not another A3 capability "
                           "outside the A3 dependency table")
        if not isinstance(reason, str) or not reason.strip():
            raise GenError(f"{cap}/overrides.json: requires_add[{dep!r}] needs a reason")
        if dep not in req_ov_keys(ov):
            raise GenError(f"{cap}/overrides.json: requires_add[{dep!r}] needs requires_methods[{dep!r}] (an added "
                           "requirement names the methods it calls)")
    req_deps = [CORE] + sorted([d for d in req_deps if d != CORE] + list(added))

    # Library edges: an A3 dependency that a shared library record (any
    # capability's `libraries`) replaces is a build dependency, not a contract
    # requirement, once every A3 reason for it is a use of the library's API.
    produced, consumed = graph_edges(inputs, cap)
    libraries = [lib for lib in all_libraries(inputs, out_dir) if cap in lib["consumers"]]
    library_edges = []
    for lib in libraries:
        for e in lib.get("replaces", []):
            if e["consumer"] != cap:
                continue
            dep = e["provider"]
            if dep not in deps:
                raise GenError(f"libraries[{lib['name']!r}] replaces {cap} -> {dep}, not in the A3 dependency table")
            if dep in removed:
                raise GenError(f"{cap}/overrides.json: {dep} is both in requires_remove and replaced by library "
                               f"{lib['name']}")
            rows, lib_issues = library_edge_evidence(inputs, cap, dep, lib, consumed)
            issues += lib_issues
            library_edges.append({"library": lib["name"], "provider": dep, "reason": e["reason"],
                                  "evidence": rows, "a3": deps.get(dep, [])})
            if not lib_issues:
                req_deps.remove(dep)
    library_rows = {lib["name"]: library_api(inputs, lib) for lib in libraries}

    # Precedence of literal and parameter templates (every capability, GEN-6): A4
    # dispatches by precedence, FastAPI by registration order. A literal route that
    # legacy registers after a parameter route matching it is unreachable today and is
    # declared in `dead_routes` with `shadowed_by` (so it drops out of `details`); any
    # other disagreement is an issue unless reviewed. `precedence.reason` is optional.
    prec_ov = ov.get("precedence")
    if prec_ov is not None and (not isinstance(prec_ov, dict) or set(prec_ov) != {"reason"}
                                or not str(prec_ov["reason"]).strip()):
        raise GenError(f"{cap}/overrides.json: precedence must be {{\"reason\": \"...\"}}")
    prec_pairs = precedence_pairs(details)
    for p in prec_pairs:
        if p["legacy"] in ("disagrees", "undetermined"):
            finding = (f"`{p['method']} {p['winner']['path']}`: A4 precedence dispatches it to "
                       f"`{p['winner']['handler']}` over `{p['loser']['path']}`, but legacy registration order "
                       f"{p['legacy']} ({p['winner']['file']}:{p['winner']['line']} vs "
                       f"{p['loser']['file']}:{p['loser']['line']})")
            entry = review.take("precedence", f"{p['method']} {p['winner']['path']} over {p['loser']['path']}",
                                finding)
            if entry is None:
                issues.append(finding)
            else:
                p["reviewed"] = entry["decision"]

    # events and RPCs from the A2 callback graph.
    topic_core = core_topic_map(core_ov)
    publish, event_rows = [], []
    pattern_reviews = []
    moved = ov.get("events", {}).get("move", {})
    a2_published = {legacy for legacy, _ in published_topics(inputs, cap)}
    for legacy, spec in moved.items():
        # A topic A2 attributes to this capability but another one raises under the
        # contract (the route that publishes it is the other capability's). The
        # target must declare the topic under its own prefix in its overrides.
        if legacy not in a2_published:
            raise GenError(f"{cap}/overrides.json: events.move[{legacy!r}] is not a topic A2 attributes to {cap}")
        if not isinstance(spec, dict) or set(spec) != {"to", "reason"} or not str(spec["reason"]).strip():
            raise GenError(f"{cap}/overrides.json: events.move[{legacy!r}] needs exactly `to` and `reason`")
        if spec["to"] == cap or spec["to"] not in inputs.capabilities:
            raise GenError(f"{cap}/overrides.json: events.move[{legacy!r}].to {spec['to']!r} is not another "
                           "A3 capability")
        target = topic_name(spec["to"], legacy)
        if target not in load_overrides(out_dir, spec["to"])[0].get("events", {}).get("publish", {}):
            raise GenError(f"{cap}/overrides.json: events.move[{legacy!r}]: {spec['to']}/overrides.json does not "
                           f"declare events.publish[{target!r}]")
    for legacy, sources in published_topics(inputs, cap):
        if legacy in moved:
            continue
        if "*" in legacy:
            finding = (f"published topic `{legacy}` is a pattern (built at run time, {sources[0]['source']}); "
                       "A4 publishes exact topics only, so each concrete topic needs a declaration")
            entry = review.take("published_pattern", legacy, finding)
            if entry is None:
                issues.append(finding)
            else:
                pattern_reviews.append((legacy, entry))
            continue
        name = topic_name(cap, legacy)
        if not NAME_RE.match(name):
            issues.append(f"topic `{legacy}` -> `{name}` is not a valid A4 name")
        publish.append({"topic": name, "major": 1})
        consumers = sorted({e["consumer"] for e in inputs.graph["edges"]
                            if e["producer"] == cap and e["kind"] == "event" and e.get("topic") == legacy})
        defs.setdefault(f"event.{name}", event_data_schema(inputs, sources[0]["source"]))
        event_rows.append((name, legacy, sources, consumers))
    ev_ov = ov.get("events", {})
    unknown_ev = sorted(set(ev_ov) - {"publish", "subscribe", "unsubscribe", "move"})
    if unknown_ev:
        raise GenError(f"{cap}/overrides.json: unknown events keys {unknown_ev}")
    dropped = ev_ov.get("unsubscribe", {})
    subscribe, sub_rows = [], []
    for e in sorted(consumed, key=lambda e: (e["producer"], e.get("topic") or "", e.get("symbol") or "")):
        if e["kind"] != "event":
            continue
        legacy = e.get("topic") or ""
        if e["producer"] == CORE:
            names = core_subscriptions(legacy, e.get("symbol") or "", topic_core)
            if not names:
                issues.append(f"subscription to core topic `{legacy}` has no mapping in core/overrides.json")
                continue
        else:
            names = [topic_name(e["producer"], legacy)]
        for name in names:
            if not SUB_RE.match(name):
                issues.append(f"subscription `{legacy}` -> `{name}` is not a valid A4 subscription")
            if name in dropped:
                continue
            entry = {"topic": name, "major": 1}
            if entry not in subscribe:
                subscribe.append(entry)
                sub_rows.append((name, legacy, e["producer"], e["source"]))
    for name, spec in ev_ov.get("subscribe", {}).items():
        if not SUB_RE.match(name):
            raise GenError(f"{cap}/overrides.json: subscription {name!r} is not a valid A4 subscription")
        if {"topic": name, "major": 1} not in subscribe:
            subscribe.append({"topic": name, "major": 1})
            sub_rows.append((name, spec.get("legacy", "-"), spec.get("producer", "?"),
                             spec.get("reason", "override")))
    publish.sort(key=lambda t: t["topic"])
    subscribe.sort(key=lambda t: t["topic"])
    for name, spec in ev_ov.get("publish", {}).items():
        if not NAME_RE.match(name):
            raise GenError(f"{cap}/overrides.json: topic {name!r} is not a valid A4 name")
        if {"topic": name, "major": 1} not in publish:
            publish.append({"topic": name, "major": 1})
            event_rows.append((name, spec.get("legacy"), [], spec.get("consumers", [])))
        if "schema" in spec:
            defs[f"event.{name}"] = spec["schema"]
    publish.sort(key=lambda t: t["topic"])
    for legacy, entry in pattern_reviews:
        topics = entry.get("topics")
        if not isinstance(topics, list) or not topics:
            raise GenError(f"{cap}/overrides.json: reviewed.published_pattern[{legacy!r}] needs `topics`, the "
                           "concrete topics declared instead of the pattern")
        missing = sorted(set(topics) - {t["topic"] for t in publish})
        if missing:
            raise GenError(f"{cap}/overrides.json: reviewed.published_pattern[{legacy!r}] names topics this "
                           f"capability does not publish: {missing}")

    rpc_ov = ov.get("rpc", {})
    rpc_decisions = ov.get("rpc_decisions", {})
    legacy_to_method = provider_legacy_map(rpc_ov)
    rpc_rows, decision_rows = [], []
    used_decisions = set()
    # Dropped A2 edges: an edge from this capability that the contract does not
    # express, with the reason (key `<kind> <symbol> <source>`, A2 form).
    dropped_spec = ov.get("dropped_edges", {})
    dropped_keys = set()
    for e in sorted(produced, key=lambda e: (e["kind"], edge_symbol(e), e["source"])):
        k = f"{e['kind']} {edge_symbol(e)} {e['source']}"
        if k in dropped_spec:
            if not str(dropped_spec[k]).strip():
                raise GenError(f"{cap}/overrides.json: dropped_edges[{k!r}] needs a reason")
            dropped_keys.add(k)
            decision_rows.append((edge_symbol(e), e["kind"], e["consumer"], e["source"],
                                  "Dropped: " + dropped_spec[k]))
    stale_dropped = sorted(set(dropped_spec) - dropped_keys)
    if stale_dropped:
        raise GenError(f"{cap}/overrides.json: dropped_edges match no A2 edge from {cap}: {stale_dropped}")
    # An event edge that wires this capability to the shared queue (`*`) is
    # expressed by the topics it publishes; with none it needs a decision.
    if not publish:
        for e in produced:
            k = f"{e['kind']} {edge_symbol(e)} {e['source']}"
            if e["kind"] == "event" and k not in dropped_keys and (e.get("topic") or "") == "*":
                issues.append(f"A2 edge `{edge_symbol(e)}` ({e['source']}) publishes onto the shared queue, but "
                              "this capability declares no topic; declare its topics or record it in dropped_edges")
    for e in sorted(produced, key=lambda e: (e.get("symbol") or "", e["consumer"])):
        if e["kind"] not in ("rpc", "shared-state"):
            continue
        if f"{e['kind']} {edge_symbol(e)} {e['source']}" in dropped_keys:
            continue
        symbol = edge_symbol(e)
        if symbol in rpc_decisions:
            used_decisions.add(symbol)
            decision_rows.append((symbol, e["kind"], e["consumer"], e["source"], rpc_decisions[symbol]))
            continue
        module, _, member = symbol.rpartition(".")
        method = legacy_to_method.get(symbol) or wire_method(symbol)
        row = next((r for r in rpc_rows if r["method"] == method), None)
        if row is None:
            sig = function_signature(inputs, module, member) if module and method not in rpc_ov else None
            row = {"method": method, "symbol": symbol, "kind": e["kind"], "consumers": set(), "sources": set(),
                   "location": sig[2] if sig else None, "async": sig[3] if sig else None}
            if sig:
                defs[f"rpc.{method}.request"] = sig[0]
                defs[f"rpc.{method}.response"] = sig[1]
            elif method not in rpc_ov:
                issues.append(f"RPC `{symbol}` ({e['kind']}): no function signature found; shape needs an override")
            rpc_rows.append(row)
        row["consumers"].add(e["consumer"])
        row["sources"].add(e["source"])
    unused_dec = sorted(set(rpc_decisions) - used_decisions)
    if unused_dec:
        raise GenError(f"{cap}/overrides.json: rpc_decisions match no A2 edge: {unused_dec}")
    for method, spec in rpc_ov.items():
        if not METHOD_RE.match(method):
            raise GenError(f"{cap}/overrides.json: rpc method {method!r} is not a valid wire method")
        row = next((r for r in rpc_rows if r["method"] == method), None)
        if row is None:
            row = {"method": method, "symbol": ", ".join(legacy_list(spec)), "kind": "rpc", "consumers": set(),
                   "sources": set(), "location": None, "async": None}
            rpc_rows.append(row)
        elif legacy_list(spec):
            row["symbol"] = ", ".join(legacy_list(spec))
        row["description"] = spec.get("description", "")
        if "faults" in spec:
            row["faults"] = check_faults(f"{cap}/overrides.json: rpc[{method!r}]", spec["faults"])
        for flag in ("streamed", "response_stream"):
            if flag in spec:
                if spec[flag] not in STREAM_MODES:
                    raise GenError(f"{cap}/overrides.json: rpc[{method!r}].{flag} must be one of {list(STREAM_MODES)}")
                row[flag] = spec[flag]
        row["consumers"] |= set(spec.get("consumers", []))
        if "location" in spec:
            row["location"] = spec["location"]
        for part in ("request", "response"):
            if part in spec:
                defs[f"rpc.{method}.{part}"] = spec[part]
        if "request" not in spec and f"rpc.{method}.request" not in defs:
            issues.append(f"RPC `{method}`: no request schema (override has none and no signature was found)")
    rpc_rows.sort(key=lambda r: r["method"])
    requires_rows = sorted(((e["producer"], e["kind"], e.get("proposed") or "", e["source"]) for e in consumed),
                           key=lambda r: r)

    # requires[].methods from the A2 edges into each provider, where every
    # call edge maps to a provider method; otherwise the requirement allows all.
    req_ov = ov.get("requires_methods", {})
    for dep in req_ov:
        if dep not in req_deps:
            raise GenError(f"{cap}/overrides.json: requires_methods names {dep}, which is not required")
    requires, req_notes = [], {}
    core_minors = core_operation_minors(core_ov)
    for dep in req_deps:
        r = {"contract": contract_name(dep), "major": 1, "min_minor": 0}
        known, unknown = required_methods(out_dir, cap, dep, consumed, core_ov)
        if dep in req_ov:
            r["methods"] = sorted(set(req_ov[dep]["methods"]))
            req_notes[dep] = (f"methods from overrides.json: {req_ov[dep].get('reason', 'no reason given')}"
                              + (f" (A2 edges give {', '.join('`' + m + '`' for m in sorted(known))})" if known else ""))
        elif known and not unknown:
            r["methods"] = sorted(known)
            req_notes[dep] = "methods from A2 call edges"
        elif unknown:
            req_notes[dep] = ("all methods allowed: A2 edges without a known provider method: "
                              + ", ".join(f"`{u}`" for u in sorted(unknown)))
            issues.append(f"requires `{contract_name(dep)}`: no method list; unmapped A2 edges "
                          + ", ".join(f"`{u}`" for u in sorted(unknown)))
        else:
            req_notes[dep] = "all methods allowed: no A2 call edge into this provider"
        for m in r.get("methods", []):
            if not METHOD_RE.match(m):
                issues.append(f"requires `{contract_name(dep)}` method `{m}` is not a valid A4 method name")
        if dep == CORE and "methods" in r:
            newer = sorted(m for m in r["methods"] if core_minors.get(m, 0) > 0)
            r["min_minor"] = max([core_minors.get(m, 0) for m in r["methods"]] + [0])
            if newer:
                req_notes[dep] += (f"; min_minor {r['min_minor']} for "
                                   + ", ".join(f"`{m}` (minor {core_minors[m]})" for m in newer))
            # A field added to an older method's response (`x-ozma-minor` in the core
            # overrides) needs a newer core than the method alone: requires_methods
            # may raise min_minor, with a reason, never lower it.
            floor = req_ov.get(dep, {}).get("min_minor")
            if floor is not None:
                why = str(req_ov[dep].get("min_minor_reason", "")).strip()
                if not isinstance(floor, int) or floor < 0 or floor > core_minor(core_ov) or not why:
                    raise GenError(f"{cap}/overrides.json: requires_methods.core.min_minor must be 0 to the core "
                                   "minor and needs min_minor_reason")
                if floor > r["min_minor"]:
                    r["min_minor"] = floor
                    req_notes[dep] += f"; min_minor {floor}: {why}"
        requires.append(r)

    for name, sch in ov.get("defs", {}).items():
        defs[name] = sch
    # Reviewed findings that block the contract; counted like generated issues.
    issues += [f"{i['id']}: {i['text']}" for i in ov.get("open_issues", [])]
    review.check_unused()

    unused = sorted(set(ov.get("routes", {})) - used_routes) + sorted(set(ov.get("http", {})) - used_http)
    if unused:
        raise GenError(f"{cap}/overrides.json: entries match no A3 route: {unused}")

    is_python = True
    manifest = {
        "id": cap,
        "version": VERSION,
        "contract": dict(ABI),
        "implementation": "python-process",
        "origin": {"kind": "in-tree"},
        "entrypoint": entrypoint_for(inputs, cap, details),
        "worker_group": "legacy",
        "provides": [{"contract": contract_name(cap), "major": 1, "minor": 0}],
        "requires": requires,
        "routes": routes,
        "events": {"publish": publish, "subscribe": subscribe},
        "resources": [],
        "dispatch": {"template": {"id": f"controller.{cap}", "revision": "1"}, "instance_key": "singleton"},
    }
    if "manifest" in ov:
        for forbidden in ("routes", "id", "provides", "events", "contract"):
            if forbidden in ov["manifest"]:
                raise GenError(f"{cap}/overrides.json: manifest.{forbidden} is generated; use routes/events overrides")
        manifest = merge_patch(manifest, ov["manifest"])
        if "objects" in manifest:
            check_objects(cap, manifest["objects"])
        is_python = manifest.get("implementation") == "python-process"
    if not is_python:
        manifest.pop("worker_group", None)

    # Leases (revision 4): host-provider kinds carry no egress; `overlap` is set
    # only to `allow`, only on an exclusive lease whose kind forbids overlap by
    # default, and only with a recorded reason (the capability tolerates two holders).
    overlap_reasons = ov.get("overlap_reasons", {})
    overlap_ids = set()
    for lease in manifest.get("resources", []):
        if lease["kind"] in HOST_LEASE_KINDS and "egress" in lease:
            raise GenError(f"{cap}/overrides.json: {lease['kind']} lease {lease['id']} cannot carry egress")
        check_egress(cap, lease)
        if "overlap" in lease:
            if (lease["overlap"] != "allow" or lease.get("use") != "exclusive"
                    or lease["kind"] not in OVERLAP_FORBID_KINDS):
                raise GenError(f"{cap}/overrides.json: lease {lease['id']} overlap {lease['overlap']!r}: set overlap "
                               "only to allow, on an exclusive storage, device, port or host-provider lease (the "
                               "default is forbid there and allow elsewhere)")
            if not str(overlap_reasons.get(lease["id"], "")).strip():
                raise GenError(f"{cap}/overrides.json: lease {lease['id']} overlap allow needs overlap_reasons")
            overlap_ids.add(lease["id"])
    if set(overlap_reasons) - overlap_ids:
        raise GenError(f"{cap}/overrides.json: overlap_reasons for leases without overlap allow: "
                       f"{sorted(set(overlap_reasons) - overlap_ids)}")

    # Contract ABI (revision 4): minor 1 exactly when the capability relies on an
    # ABI 1.1 feature: a 1.1 manifest field, providing a streamed rpc method,
    # calling a method that requires streaming, or a recorded wire reason
    # (`abi_1_1`, for example a rule on `context.auth_method`). The manifest
    # minor is the floor the worker must negotiate, so a 1.0 connection can
    # never strand a 1.1 feature.
    abi_reasons = abi_manifest_features(manifest)
    abi_reasons += [f"provides streamed rpc `{r['method']}` ("
                    + ", ".join(f"{f} {r[f]}" for f in ("streamed", "response_stream") if f in r) + ")"
                    for r in rpc_rows if "streamed" in r or "response_stream" in r]
    for r in requires:
        dep = r["contract"][len(CONTRACT_PREFIX) + 1:]
        modes = stream_modes(out_dir, dep, core_ov)
        for m in r.get("methods", []):
            if "required" in modes.get(m, {}).values():
                abi_reasons.append(f"calls `{m}` of {dep}, which requires streamed rpc")
    if abi_ov is not None:
        abi_reasons.append(abi_ov["reason"])
    # Revision 5: minor 2 exactly when the manifest uses an ABI 1.2 field. A 1.2
    # manifest also gets every 1.1 feature, so its 1.1 reasons are kept beside it.
    abi12_reasons = abi12_manifest_features(manifest)
    # Revision 6: minor 3 when a route uses pass_typed or a provided method documents
    # a fault code (codes are sent only on a 1.3 connection, so a 1.2 connection
    # would strand them).
    abi13_reasons = abi13_manifest_features(manifest)
    abi13_reasons += [f"provides `{r['method']}` with fault code"
                      + ("s " if sum("code" in f for f in r["faults"]) > 1 else " ")
                      + ", ".join(f"`{f['fault']}`/`{f['code']}`" for f in r["faults"] if "code" in f)
                      for r in rpc_rows if any("code" in f for f in r.get("faults", []))]
    # Revision 7: minor 4 when a route uses browser_session (a principal or
    # auth_failed on an auth none route is invalid_request below 1.4).
    abi14_reasons = abi14_manifest_features(manifest)
    # Revision 8: minor 5 when a route uses forward.content_types (a core below 1.5
    # would pass the node's content type unchecked).
    abi15_reasons = abi15_manifest_features(manifest)
    # Revision 9 (candidate only): minor 6 when actual route declarations use
    # ordered context.credentials (more than one credential source). The
    # candidate switch requires at least one such declaration; without one it
    # fails closed instead of claiming ABI 1.6. No default ABI changes.
    contract_revision = CONTRACT_REVISION
    if media_abi16_candidate:
        if cap != "media":
            raise GenError("--media-abi16-candidate supports only --cap media")
        abi16_reasons = abi16_manifest_features(manifest)
        if not abi16_reasons:
            raise GenError(
                "media declares no multi-source credential route; refusing --media-abi16-candidate "
                "(ordered context.credentials requires actual multi-source declarations)"
            )
        minor = 6
        contract_revision = CANDIDATE_CONTRACT_REVISION
    else:
        abi16_reasons = []
        minor = (5 if abi15_reasons else 4 if abi14_reasons else 3 if abi13_reasons else 2 if abi12_reasons
                 else 1 if abi_reasons else ABI["minor"])
    manifest["contract"] = {"major": ABI["major"], "minor": minor}
    for r in manifest["requires"]:
        if not NAME_RE.match(r["contract"]):
            issues.append(f"required contract `{r['contract']}` is not a valid A4 name")
    if not ID_RE.match(cap):
        issues.append(f"capability id `{cap}` is not a valid A4 id")

    # Route set gate: manifest (path, method) pairs == A3 ownership for cap,
    # minus the operations declared dead (listed explicitly, never silently).
    a3_ops = cap_operations(inputs, cap)
    a3_pairs = {(d["tpath"], d["method"]) for d in details}
    a3_raw = {(o["path"], o["method"]) for o in a3_ops}
    if len(a3_raw) != len(details) + len(dead) + len(core_moved):
        issues.append("A3 lists an operation twice")
    new_pairs = {(d["tpath"], d["method"]) for d in new_details}
    man_pairs = {(r["path"], m) for r in manifest["routes"] for m in r["methods"]} - new_pairs
    gate = {
        "a3_paths": len({o["path"] for o in a3_ops if o["source"] in ("pinned", "working-tree")}),
        "a3_operations": len(a3_ops),
        "manifest_routes": len(manifest["routes"]),
        "route_set_equal": a3_pairs == man_pairs,
        "missing": sorted(f"{m} {p}" for p, m in a3_pairs - man_pairs),
        "extra": sorted(f"{m} {p}" for p, m in man_pairs - a3_pairs),
        "excluded_dead": sorted(dead),
        "moved_to_core": sorted(core_moved),
        "new_routes": sorted(d["key"] for d in new_details),
    }
    if not gate["route_set_equal"]:
        issues.append(f"route set differs from A3 ownership: missing={gate['missing']} extra={gate['extra']}")

    # Core-local policy entries this capability's routes need (by route ID).
    policy_defs = core_ov.get("local_policy", {})
    local_policy: dict = {}
    by_id = {r["id"]: r for r in manifest["routes"]}
    for d in details + new_details:
        for k in d["local_policy"]:
            if k not in policy_defs or k == "unauthenticated" or policy_defs[k].get("per", "route") != "route":
                raise GenError(f"{cap}/overrides.json: routes[{d['method']} {d['path']}].local_policy names "
                               f"{k!r}; route keys in core/overrides.json local_policy: "
                               f"{sorted(x for x, v in policy_defs.items() if x != 'unauthenticated' and v.get('per', 'route') == 'route')}")
            if k in POLICY_REPLACED_BY and manifest["contract"]["minor"] >= 1:
                raise GenError(f"{cap}/overrides.json: routes[{d['method']} {d['path']}].local_policy names {k!r}, "
                               f"but this manifest is ABI 1.1 and declares route {POLICY_REPLACED_BY[k]!r} instead "
                               "(revision 4: a set check rejects the listing for 1.1 manifests)")
            need = policy_defs[k].get("auth", "any")
            if need != "any" and (by_id[d["route_id"]].get("auth", "required") != need):
                raise GenError(f"{cap}: route {d['route_id']} is listed for local policy {k!r}, which needs "
                               f"auth {need}")
            local_policy.setdefault(k, set()).add(d["route_id"])
    local_policy = {k: sorted(v) for k, v in sorted(local_policy.items())}
    redundant = sorted(f"{d['method']} {d['path']}: override {d['override'].get('scope') or 'auth none'} equals "
                       f"the derived {d['derived']}"
                       for d in details if ("scope" in d["override"] or d["override"].get("auth") == "none")
                       and (d["override"].get("scope") or "auth none") == d["derived"])

    schema_doc = contract_schema(cap, inputs, defs)
    doc = {"schema": SCHEMA, "manifest": manifest}
    fixture_prov, fixtures = fixture_rows(out_dir, cap)
    md = render_contract_md(inputs, cap, manifest, details, shapes, rpc_rows, event_rows, sub_rows, requires_rows,
                            deps, removed, issues, ov, gate, decision_rows, req_notes, review.rows, dead,
                            local_policy, abi_reasons=abi_reasons, abi12_reasons=abi12_reasons,
                            abi13_reasons=abi13_reasons, abi14_reasons=abi14_reasons, abi15_reasons=abi15_reasons,
                            abi16_reasons=abi16_reasons, contract_revision=contract_revision,
                            libraries=libraries, library_rows=library_rows, library_edges=library_edges,
                            prec_pairs=prec_pairs, fixture_prov=fixture_prov, fixtures=fixtures, moved=core_moved,
                            new_details=new_details, port=port)
    if cap in DRAFT_CAPS:
        files = {"manifest.draft.json": dump_json(doc)}
    else:
        files = {"manifest.json": dump_json(doc), "contract.md": md, "contract.schema.json": dump_json(schema_doc)}
    if cap in INVENTORY_CAPS:
        files["inventory.json"] = json.dumps(inventory_doc(inputs, cap, ov), indent=2) + "\n"
    index = {"overrides_sha256": ov_sha, "contract_minor": manifest["contract"]["minor"],
             "routes": len(manifest["routes"]),
             "operations": gate["a3_operations"], "route_set_equal": gate["route_set_equal"],
             "issues": len(issues), "reviewed": len(review.rows)}
    if resolved:
        index["resolved_issues"] = len(resolved)
    if dead:
        index["excluded_dead"] = gate["excluded_dead"]
    if core_moved:
        index["moved_to_core"] = gate["moved_to_core"]
    if new_details:
        index["new_routes"] = gate["new_routes"]
    if local_policy:
        index["local_policy"] = local_policy
    if port:
        index["port"] = port
    if libraries:
        index["libraries"] = {lib["name"]: {"owner": lib["owner"], "consumers": list(lib["consumers"]),
                                            "api_sha256": sha256_bytes(dump_json(library_rows[lib["name"]]).encode())}
                              for lib in libraries}
    if library_edges:
        index["library_edges"] = [{"library": e["library"], "replaces_requirement": e["provider"],
                                   "contract_requirement_dropped": e["provider"] not in req_deps}
                                  for e in library_edges]
    if fixtures:
        index["fixtures"] = {f["copy"]: f["sha256"] for f in fixtures}
    if cap in DRAFT_CAPS:
        index["draft"] = DRAFT_CAPS[cap]
    return {
        "files": files,
        "index": index,
        "issues": issues,
        "manifest": manifest,
        "rpc_rows": rpc_rows,
        "reviewed": review.rows,
        "redundant": redundant,
        "details": details,
        "open_issues": ov.get("open_issues", []),
        "resolved_issues": resolved,
        "libraries": libraries,
        "library_edges": library_edges,
        "port": port,
    }


def contract_schema(cap: str, inputs: Inputs, defs: dict) -> dict:
    return {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": f"https://ozma.dev/schemas/controller/{cap}/contract-v1.schema.json",
        "title": f"{contract_name(cap)}/1 payloads",
        "$comment": (f"Generated by tools/controller_migration/manifest_gen.py from the A3 inventory "
                     f"{inputs.inventory_sha256}. Definitions: http.<route id>.<METHOD>.request|response, "
                     f"rpc.<method>.request|response, event.<topic>. Do not edit; use overrides.json."),
        "$defs": dict(sorted(defs.items())),
    }


def _schema_inline(schema) -> str:
    return "`" + json.dumps(schema, sort_keys=True, ensure_ascii=False) + "`"


def render_sections(w, sections):
    for sec in sections:
        w(f"## {sec['title']}")
        w("")
        for para in sec.get("body", []):
            w(para)
            w("")


def render_libraries(w, cap, libraries, library_rows, library_edges):
    w("## Libraries")
    w("")
    w("Shared libraries this capability owns or links (`libraries` in the owner's `overrides.json`). A library "
      "is a build dependency: no route, RPC, event or lease crosses it, it runs in the linking capability's "
      "process with that capability's resources, and it orders nothing at load or cutover.")
    w("")
    for lib in libraries:
        role = "owner" if lib["owner"] == cap else "consumer"
        src = lib.get("python_source", {})
        w(f"### `{lib['name']}` ({lib.get('kind', 'library')}; this capability: {role})")
        w("")
        w(f"- Owner (writes and qualifies the port): `{lib['owner']}`. Consumers: "
          + ", ".join(f"`{c}`" for c in lib["consumers"]) + ".")
        if src:
            w(f"- Python reference today: {', '.join('`' + m + '`' for m in src.get('modules', []))}, which A3 assigns "
              f"to `{src.get('owner', '?')}`; the legacy worker keeps importing them until the port replaces them.")
        if lib.get("must_not_depend_on"):
            w("- Must not depend on: " + ", ".join(f"`{d}`" for d in lib["must_not_depend_on"]) + ".")
        for e in lib.get("replaces", []):
            w(f"- Replaces the A3 contract dependency `{e['consumer']}` -> `{e['provider']}`: {e['reason']}")
        for n in lib.get("notes", []):
            w(f"- {n}")
        w("")
        w("API surface kept by the library, read from the Python source:")
        w("")
        w("| Module | Symbol | Signature | Fields and methods | Defined at |")
        w("|---|---|---|---|---|")
        for r in library_rows.get(lib["name"], []):
            sig = r["signature"].replace("|", "\\|")
            detail = (r["detail"] or "-").replace("|", "\\|")
            w(f"| `{r['module']}` | `{r['name']}` | `{sig}` | {detail} | `{r['location']}` |")
        w("")
        for e in [e for e in library_edges if e["library"] == lib["name"]]:
            w(f"Evidence that every A3 reason for `{cap}` -> `{e['provider']}` ({'; '.join(e['a3'])}) is a use of this "
              "API:")
            w("")
            w("| Edge | Site | Uses | In the API |")
            w("|---|---|---|---|")
            for kind, site, uses, ok in e["evidence"]:
                w(f"| {kind} | `{site}` | {uses} | {'yes' if ok else '**no**'} |")
            w("")


def render_contract_md(inputs, cap, manifest, details, shapes, rpc_rows, event_rows, sub_rows, requires_rows,
                       deps, removed, issues, ov, gate, decision_rows, req_notes, reviewed_rows=(), dead=None,
                       local_policy=None, abi_reasons=(), abi12_reasons=(), abi13_reasons=(), abi14_reasons=(),
                       abi15_reasons=(), abi16_reasons=(), contract_revision=CONTRACT_REVISION, libraries=(),
                       library_rows=None,
                       library_edges=(), prec_pairs=(), fixture_prov=None, fixtures=(), moved=None,
                       new_details=(), port=None) -> str:
    L = []
    w = L.append
    w(f"# Capability contract: `{contract_name(cap)}` major 1")
    w("")
    w("Generated by `tools/controller_migration/manifest_gen.py` from the A3 inventory; do not edit. "
      "Refine through `overrides.json` in this directory and regenerate.")
    w("")
    w(f"- A3 inventory SHA-256: `{inputs.inventory_sha256}`")
    w(f"- Manifest: `manifest.json` (unsigned source; signed at build/release). Payload schemas: `contract.schema.json`.")
    w(f"- Implementation now: `{manifest['implementation']}`, entrypoint `{manifest['entrypoint']}` (legacy module).")
    abi = manifest["contract"]
    if abi16_reasons:
        w(f"- Contract ABI {abi['major']}.{abi['minor']} ({contract_revision}): uses ABI 1.6: "
          + "; ".join(abi16_reasons) + "."
          + (" Also ABI 1.5: " + "; ".join(abi15_reasons) + "." if abi15_reasons else "")
          + (" Also ABI 1.4: " + "; ".join(abi14_reasons) + "." if abi14_reasons else "")
          + (" Also ABI 1.3: " + "; ".join(abi13_reasons) + "." if abi13_reasons else "")
          + (" Also ABI 1.2: " + "; ".join(abi12_reasons) + "." if abi12_reasons else "")
          + (" Also ABI 1.1: " + "; ".join(abi_reasons) + "." if abi_reasons else "")
          + " Loads only on a core serving 1.6. On ABI 1.6, a route declaring multiple credential sources "
            "receives every present declared source in declaration order in `context.credentials`; "
            "`context.credential` remains the singular first-entry compatibility alias. ABI 1.2–1.5 "
            "connections receive only that singular first source and no `context.credentials`.")
    elif abi15_reasons:
        w(f"- Contract ABI {abi['major']}.{abi['minor']} ({contract_revision}): uses ABI 1.5: "
          + "; ".join(abi15_reasons) + "."
          + (" Also ABI 1.4: " + "; ".join(abi14_reasons) + "." if abi14_reasons else "")
          + (" Also ABI 1.3: " + "; ".join(abi13_reasons) + "." if abi13_reasons else "")
          + (" Also ABI 1.2: " + "; ".join(abi12_reasons) + "." if abi12_reasons else "")
          + (" Also ABI 1.1: " + "; ".join(abi_reasons) + "." if abi_reasons else "")
          + " Loads only on a core serving 1.5.")
    elif abi14_reasons:
        w(f"- Contract ABI {abi['major']}.{abi['minor']} ({contract_revision}): uses ABI 1.4: "
          + "; ".join(abi14_reasons) + "."
          + (" Also ABI 1.3: " + "; ".join(abi13_reasons) + "." if abi13_reasons else "")
          + (" Also ABI 1.2: " + "; ".join(abi12_reasons) + "." if abi12_reasons else "")
          + (" Also ABI 1.1: " + "; ".join(abi_reasons) + "." if abi_reasons else "")
          + " Loads only on a core serving 1.4.")
    elif abi13_reasons:
        w(f"- Contract ABI {abi['major']}.{abi['minor']} ({contract_revision}): uses ABI 1.3: "
          + "; ".join(abi13_reasons) + "."
          + (" Also ABI 1.2: " + "; ".join(abi12_reasons) + "." if abi12_reasons else "")
          + (" Also ABI 1.1: " + "; ".join(abi_reasons) + "." if abi_reasons else "")
          + " Loads only on a core serving 1.3.")
    elif abi12_reasons:
        w(f"- Contract ABI {abi['major']}.{abi['minor']} ({contract_revision}): uses ABI 1.2: "
          + "; ".join(abi12_reasons) + "." + (" Also ABI 1.1: " + "; ".join(abi_reasons) + "." if abi_reasons else "")
          + " Loads only on a core serving 1.2.")
    else:
        w(f"- Contract ABI {abi['major']}.{abi['minor']} ({contract_revision}): "
          + ("uses ABI 1.1: " + "; ".join(abi_reasons) + "." if abi_reasons
             else "uses no ABI 1.1 to 1.5 feature, so it stays 1.0 and loads on any core from 1.0."))
    if port:
        w(f"- Port (R-{cap}): branch `{port['branch']}` at `{port['commit']}`, status "
          + ("**impl** (R-" + cap + ".impl delivered)"
             if port["status"] == "impl" else "**in progress** (R-" + cap + ".impl not delivered)") + ".")
    w(f"- Dispatch: template `{manifest['dispatch']['template']['id']}@{manifest['dispatch']['template']['revision']}`, "
      f"instance key `{manifest['dispatch']['instance_key']}`.")
    excl = gate.get("excluded_dead", [])
    w(f"- Route gate: {gate['a3_operations']} A3 operations, {gate['manifest_routes']} manifest routes, "
      f"route set equal to A3 ownership"
      + (f" minus {len(excl)} declared dead handler{'s' if len(excl) != 1 else ''} ("
         + ", ".join(f"`{k}`" for k in excl) + ")" if excl else "")
      + (f", minus {len(gate['moved_to_core'])} operation{'s' if len(gate['moved_to_core']) != 1 else ''} the core "
         "serves (" + ", ".join(f"`{k}`" for k in gate["moved_to_core"]) + ", see *Routes the core serves*)"
         if gate.get("moved_to_core") else "")
      + (f", plus {len(gate['new_routes'])} new route{'s' if len(gate['new_routes']) != 1 else ''} without a legacy "
         "handler (" + ", ".join(f"`{k}`" for k in gate["new_routes"]) + ")" if gate.get("new_routes") else "")
      + f": **{'yes' if gate['route_set_equal'] else 'NO'}**.")
    w("")
    for note in ov.get("notes", []):
        w(note)
        w("")
    render_sections(w, ov.get("sections", []))
    w("## Provides")
    w("")
    for p in manifest["provides"]:
        w(f"- `{p['contract']}` {p['major']}.{p['minor']}")
    w("")
    w("## Requires")
    w("")
    for r in manifest["requires"]:
        dep = r["contract"][len(CONTRACT_PREFIX) + 1:]
        ev = ("implicit for every capability" if dep == CORE else "; ".join(deps.get(dep, []))
              or "not in the A3 table; added by overrides.json: " + ov.get("requires_add", {}).get(dep, "?"))
        w(f"- `{r['contract']}` {r['major']}.{r['min_minor']}+ ({ev}). "
          + (f"Methods: {', '.join('`' + m + '`' for m in r['methods'])}; " if "methods" in r else "")
          + req_notes.get(dep, "") + ".")
    for dep, reason in sorted(removed.items()):
        w(f"- Not required: `{contract_name(dep)}` (A3 table: {'; '.join(deps.get(dep, []))}). {reason}")
    required = {r["contract"] for r in manifest["requires"]}
    for e in library_edges:
        if contract_name(e["provider"]) in required:
            w(f"- Still required: `{contract_name(e['provider'])}`: library `{e['library']}` would replace it, but "
              "not every A3 reason is a use of the library API (see *Libraries* and *Open issues*).")
        else:
            w(f"- Not required: `{contract_name(e['provider'])}` (A3 table: {'; '.join(e['a3'])}). Replaced by the "
              f"library edge `{e['library']}` (see *Libraries*): {e['reason']}")
    w("")
    if libraries:
        render_libraries(w, cap, libraries, library_rows or {}, library_edges)
    if requires_rows:
        w("Calls, reads and imports this capability makes into others today (A2 edges, consumer = this capability):")
        w("")
        w("| Provider | Kind | Proposed | Source |")
        w("|---|---|---|---|")
        for prod, kind, prop, src in requires_rows:
            w(f"| {prod} | {kind} | `{prop}` | `{src}` |")
        w("")
    w("## Routes")
    w("")
    w("Paths are A4 revision 2 templates, matched exactly; `{name:path}` is a tail. Scopes are what the code "
      "enforces today: the larger of the auth middleware's `_required_scope` and the handler's `_require_scope` "
      "guards; `auth none` marks a route the middleware lets through without a user credential "
      "(see `capabilities/README.md`).")
    w("")
    w("| Route ID | Methods | Path | Scope | Kind |")
    w("|---|---|---|---|---|")
    for r in manifest["routes"]:
        extra = "".join(f", {k}={'+'.join(r[k]) if isinstance(r[k], list) else r[k]}"
                        for k in ("principals", "client_cert", "timeout_ms", "max_body_bytes", "max_message_bytes")
                        if k in r)
        if "credential" in r:
            extra += f", credential={r['credential']['kind']}"
        if "forward" in r:
            extra += f", forward={r['forward'].get('errors', 'map')}" + (
                "+pass_typed" if "pass_typed" in r["forward"] else "")
        if "browser_session" in r:
            extra += f", browser_session={r['browser_session']}"
        cls = "auth none" + (" (write)" if unauthenticated_write(r) else "") if r.get("auth") == "none" \
            else r["scope"]
        w(f"| `{r['id']}` | {', '.join(r['methods'])} | `{r['path']}` | {cls}{extra} | {r['kind']} |")
    w("")
    if dead:
        w("Declared dead handlers (`dead_routes` in `overrides.json`): unreachable today, so they are not routes "
          "of this contract. The A3 route gate excludes exactly these operations.")
        w("")
        w("| Operation | Handler | Shadowed by | Reason |")
        w("|---|---|---|---|")
        for key, e in sorted(dead.items()):
            w(f"| `{key}` | `{e['handler']}` at `{e['file']}:{e['line']}` | "
              f"{'`' + e['shadowed_by'] + '`' if e.get('shadowed_by') else '-'} | {e['reason']} |")
        w("")
    if moved:
        w("### Routes the core serves")
        w("")
        w("Operations A3 assigns to this capability that the core serves instead (`core_routes` in "
          "`overrides.json`, by a core decision). They are in the core's route table and `reserved_routes` "
          "(`capabilities/core/core.json`); the A3 route gate excludes exactly these.")
        w("")
        w("| Operation | Legacy handler | Decision | Reason |")
        w("|---|---|---|---|")
        for key, e in sorted(moved.items()):
            w(f"| `{key}` | `{e['op']['handler']}` at `{e['op']['file']}:{e['op']['line']}` | {e['decision']} | "
              f"{e['reason']} |")
        w("")
    if new_details:
        w("### Routes without a legacy handler")
        w("")
        w("Routes this contract adds (`new_routes` in `overrides.json`); A3 has no operation for them, so the "
          "route gate lists them apart.")
        w("")
        w("| Operation | Route ID | Class | Basis |")
        w("|---|---|---|---|")
        for d in new_details:
            cls = "auth none" if d["auth"] == "none" else d["scope"]
            w(f"| `{d['key']}` | `{d['route_id']}` | {cls} | {'; '.join(d['basis'])}"
              + (f" ({d['issue']})" if d.get("issue") else "") + " |")
        w("")
    cred_routes = [r for r in manifest["routes"] if "credential" in r]
    if cred_routes:
        if abi16_reasons:
            w("Credential routes (ABI 1.2, A4.5 *Credential routes*; extended at ABI 1.6 by A4.9, SDK `1a6d8b1`, "
              "revision 9): the handler verifies a token of its own. The edge removes every listed source from the "
              "forwarded request and never logs a value. On ABI 1.6, a route declaring multiple sources preserves "
              "every present declared source in declaration order in `context.credentials` as secret-redacted "
              "`{kind, in, name, value}` entries (multiple-source fallback routes keep an invalid earlier source "
              "beside later valid ones; for example direct stream `GET /Videos/{item_id}/stream` and "
              "`/emby/Videos/{item_id}/stream` keep an invalid `api_key` beside a valid `x-emby-token` or "
              "`authorization` in declaration order); `context.credential` is the first present entry as the "
              "singular compatibility alias. On ABI 1.2–1.5 the edge sends only the first present source in "
              "`context.credential` and never `context.credentials`; without any present source the handler "
              "answers as legacy did for a missing token. Each route is listed in local policy "
              "`credential_routes`. The ABI 1.6 ordered-credential requirement is gated by the actual source "
              "declarations below: " + "; ".join(abi16_reasons) + ".")
        else:
            w("Credential routes (ABI 1.2, A4.5 *Credential routes*): the handler verifies a token of its own. The "
              "edge takes the first present source, removes every listed source from the forwarded request, puts it "
              "in `context.credential` `{kind, in, name, value}` and never logs the value; without one the handler "
              "answers as legacy did for a missing token. Each is listed in local policy `credential_routes`.")
        w("")
        w("| Route ID | Kind | Sources, in order |")
        w("|---|---|---|")
        for r in cred_routes:
            srcs = ", ".join(f"{s['in']} `{s['name']}`" + (" (Bearer, scheme removed)" if s.get("scheme") else "")
                             for s in r["credential"]["sources"])
            w(f"| `{r['id']}` | `{r['credential']['kind']}` | {srcs} |")
        w("")
    bs_routes = [r for r in manifest["routes"] if "browser_session" in r]
    if bs_routes:
        w("Optional browser session routes (ABI 1.4, A4.7 *Optional browser session*): `auth: none` http routes "
          "with safe methods only. The edge reads `ozma_session` from every `cookie` field, validates it against the "
          "core's session store whether or not the request has `authorization`, and never forwards the cookie. A "
          "valid session (one value, or several equal ones, whose user holds a scope) adds `principal` (kind "
          "`user`), the user's current `scopes`, `session` and `auth_method: browser_session`; an unknown, expired, "
          "revoked or conflicting value adds `auth_failed: true` and no principal; no cookie adds nothing. The edge "
          "never answers 401 or 403 for the session and checks no scope; the handler decides. A route credential "
          "on the same route is taken independently. Each is listed in local policy `browser_session_optional` "
          "(and stays under `unauthenticated`); requests keep no receipt (read route).")
        w("")
        w("| Route ID | Methods | Also credential |")
        w("|---|---|---|")
        for r in bs_routes:
            w(f"| `{r['id']}` | {', '.join(r['methods'])} | "
              + (f"`{r['credential']['kind']}`" if "credential" in r else "no") + " |")
        w("")
    if manifest.get("objects"):
        w("Object permissions (ABI 1.5, A4.8 *Object permissions*, core OBJECT-PERMISSIONS): the core keeps an owner "
          "and grants per object of these types. Allowed: `admin` scope, the owner, or an unexpired grant to the "
          "principal or its core role listing the action; read scope alone allows nothing. `share` holders grant "
          "only actions they hold, never `share`.")
        w("")
        w("| Object type | Actions | Description |")
        w("|---|---|---|")
        for o in manifest["objects"]:
            w(f"| `{o['type']}` | {', '.join(f'`{a}`' for a in o['actions'])} | {o.get('description', '')} |")
        w("")
    fwd_routes = [r for r in manifest["routes"] if "forward" in r]
    if fwd_routes:
        w("Edge-forward routes (ABI 1.2, A4.5 *Edge-forward responses*; A4.6 *Typed node errors*): when the capability answers with "
          "`ozma-node-forward`, the edge renders the node's response with this policy. A node 401 or 403 is always "
          "502 `node_credential_rejected` and an unreachable node 502 `Node unreachable`.")
        w("")
        w("A4.6 `pass_typed` (ABI 1.3): a node error document that a matcher accepts (status listed, body "
          "predicate true, at most 64 KiB, identity encoding, strict JSON) passes with the node's status and bytes; "
          "a node 401 or 403 never does.")
        w("")
        w("| Route ID | Errors | Node headers kept | Headers set | Typed node errors passed |")
        w("|---|---|---|---|---|")
        for r in fwd_routes:
            f = r["forward"]
            keep = f.get("headers", {}).get("keep")
            kept = "default (" + ", ".join(FORWARD_HEADERS_DEFAULT) + ")" if keep is None else (", ".join(
                f"`{h}`" for h in keep) or "none")
            add = ", ".join(f"`{k}: {v}`" for k, v in sorted(f.get("headers", {}).get("add", {}).items())) or "none"
            typed = (check_pass_typed(r["id"], f["pass_typed"], f.get("errors", "map")).split(": ", 1)[1]
                     if "pass_typed" in f else "none")
            w(f"| `{r['id']}` | {f.get('errors', 'map')} | {kept} | {add} | {typed} |")
        w("")
    if local_policy:
        w("Core-local policy entries these routes need (written to `capabilities/local-policy.json`):")
        w("")
        for k, ids in local_policy.items():
            w(f"- `{k}`: {', '.join('`' + i + '`' for i in ids)}")
        w("")
    if ov.get("precedence") is not None or prec_pairs or any(e.get("shadowed_by") for e in (dead or {}).values()):
        w("### Literal and parameter templates")
        w("")
        w("Templates of this capability that match a common path with different shapes. A4 dispatches by "
          "precedence (compared segment by segment from the left, a static segment beats a parameter and a "
          "parameter beats a tail); FastAPI dispatches by registration order, which within one module is definition "
          "order. `agrees`: the more specific handler is registered first, so legacy and A4 dispatch every path the "
          "same way; `disagrees` or `undetermined` is an open issue unless reviewed. A literal route that legacy "
          "registers after a parameter route matching it is unreachable today and is declared dead (see *Declared "
          "dead handlers*), so the parameter route keeps serving it under A4. "
          + (ov["precedence"]["reason"] if ov.get("precedence") else ""))
        w("")
        if prec_pairs:
            w("| Method | Wins (A4) | Handler | Over | Handler | Segment | Legacy order |")
            w("|---|---|---|---|---|---|---|")
            for p in prec_pairs:
                a, b = p["winner"], p["loser"]
                w(f"| {p['method']} | `{a['tpath']}` | `{a['handler']}` (`{a['file']}:{a['line']}`) | `{b['tpath']}` | "
                  f"`{b['handler']}` (`{b['file']}:{b['line']}`) | {p['segment']} | {p['legacy']} |")
            counts = defaultdict(int)
            for p in prec_pairs:
                counts[p["legacy"]] += 1
            w("")
            w(f"{len(prec_pairs)} pairs: " + ", ".join(f"{n} {k}" for k, n in sorted(counts.items())) + "."
              + "".join(f" Reviewed `{p['method']} {p['winner']['tpath']}` over `{p['loser']['tpath']}`: "
                        f"{p['reviewed']}" for p in prec_pairs if p.get("reviewed")))
        else:
            w("None.")
        w("")
    w("## HTTP operations")
    w("")
    for s in shapes:
        d = s["detail"]
        w(f"### `{s['key']}`")
        w("")
        if s["summary"]:
            w(s["summary"].strip().splitlines()[0])
            w("")
        w(f"- Route `{d['route_id']}`, {'auth none' if d['auth'] == 'none' else 'scope `' + str(d['scope']) + '`'}; "
          f"basis: {'; '.join(d['basis']) or 'none'}.")
        w(f"- Handler `{d['handler']}` at `{d['file']}:{d['line']}` ({d['source']}).")
        for n in d["notes"]:
            w(f"- Note: {n}.")
        for p in s["params"]:
            w(f"- {p['in']} parameter `{p['name']}`{' (required)' if p['required'] else ''}: {_schema_inline(p['schema'])}")
        w(f"- Request body: {'`#/$defs/' + s['request'] + '`' if s['request'] else 'none'}")
        w(f"- Response 200: {'`#/$defs/' + s['response'] + '`' if s['response'] else 'unspecified'}")
        for status, texts in s["errors"].items():
            w(f"- Error {status}: " + "; ".join(f"`{t}`" for t in texts))
        for n in s["notes"]:
            w(f"- {n}")
        w("")
    w("## RPC operations provided")
    w("")
    if not rpc_rows:
        w("None. No other capability calls or reads this capability today (A2).")
    else:
        w("Method names follow the A4 revision 2 grammar (dotted segments of `[a-z0-9][a-z0-9_-]*`). "
          "Shapes: `rpc.<method>.request|response` in `contract.schema.json`.")
        w("")
        w("Streams: `streamed` (request body as `stream` data frames) and `response_stream` (streamed result), "
          "ABI 1.1 streamed rpc; `optional` means small payloads may still travel inline.")
        w("")
        w("| Method | Legacy symbol | Kind | Consumers | Streams | Defined at |")
        w("|---|---|---|---|---|---|")
        for r in rpc_rows:
            streams = ", ".join(f"{f} {r[f]}" for f in ("streamed", "response_stream") if f in r) or "-"
            w(f"| `{r['method']}` | `{r['symbol'] or '-'}` | {r['kind']} | {', '.join(sorted(r['consumers'])) or '-'} | "
              f"{streams} | `{r['location'] or '?'}` |")
        described = [r for r in rpc_rows if r.get("description")]
        if described:
            w("")
        for r in described:
            w(f"- `{r['method']}`: {r['description']}")
        faulted = [r for r in rpc_rows if r.get("faults")]
        if faulted:
            w("")
            w("Documented faults (`faults` in `overrides.json`). A code (ABI 1.3, revision 6 *Fault codes*) is sent "
              "beside `Err` only on a 1.3 connection and rendered by the edge as a top-level `code` member; the "
              "fault alone decides the HTTP status and retries.")
            w("")
            w("| Method | Fault | Code | When |")
            w("|---|---|---|---|")
            for r in faulted:
                for f in r["faults"]:
                    w(f"| `{r['method']}` | `{f['fault']}` | {'`' + f['code'] + '`' if 'code' in f else '-'} | "
                      f"{f['when']} |")
    w("")
    if decision_rows:
        w("A2 edges from this capability that are not RPC operations, with the recorded decision:")
        w("")
        w("| Legacy symbol | Kind | Consumer | Source | Decision |")
        w("|---|---|---|---|---|")
        for sym, kind, consumer, src, why in decision_rows:
            w(f"| `{sym}` | {kind} | {consumer} | `{src}` | {why} |")
        w("")
    w("## Events")
    w("")
    if not event_rows:
        w("Publishes: none.")
    else:
        w("| Topic (major 1) | Legacy topic | Published at | Consumers |")
        w("|---|---|---|---|")
        for name, legacy, sources, consumers in sorted(event_rows):
            w(f"| `{name}` | `{legacy or '-'}` | {', '.join('`' + s['source'] + '`' for s in sources) or 'new'} | "
              f"{', '.join(sorted(consumers)) or '-'} |")
    w("")
    for legacy, spec in sorted(ov.get("events", {}).get("move", {}).items()):
        w(f"- Not published here: legacy `{legacy}` (A2 attributes it to {cap}) is published by {spec['to']} as "
          f"`{topic_name(spec['to'], legacy)}`. {spec['reason']}")
    if ov.get("events", {}).get("move"):
        w("")
    if sub_rows:
        w("| Subscribes to | Legacy topic | Producer | Consumed at |")
        w("|---|---|---|---|")
        for name, legacy, prod, src in sorted(sub_rows):
            w(f"| `{name}` | `{legacy}` | {prod} | `{src}` |")
    else:
        w("Subscribes: none.")
    w("")
    w("## Resources")
    w("")
    if manifest["resources"]:
        w("| ID | Kind | Name | Use | Access |")
        w("|---|---|---|---|---|")
        for r in manifest["resources"]:
            use = r["use"] + (f" within {r['share_within']}" if "share_within" in r else "")
            w(f"| `{r['id']}` | {r['kind']} | `{r['name']}` | {use} | {r['access']} |")
    else:
        w("No lease requests declared yet.")
    w("")
    for lid, why in sorted(ov.get("overlap_reasons", {}).items()):
        w(f"- `{lid}` overlap allow: {why}")
    for n in ov.get("resource_notes", []):
        w(f"- {n}")
    hints = resource_candidates(inputs, cap)
    if hints:
        w("")
        w("Resource hints found in the capability's modules (review into `overrides.json`):")
        w("")
        for h in hints:
            w(f"- {h}")
    w("")
    if fixture_prov is not None:
        w("## Fixtures")
        w("")
        w(f"Copied into `fixtures/` with provenance in `fixtures/{FIXTURE_PROVENANCE}`; the generator checks each "
          "copy against its recorded digest. " + str(fixture_prov.get("description", "")))
        w("")
        cap_src = fixture_prov.get("capture", {})
        if cap_src:
            w(f"- Source: `{fixture_prov.get('source', '?')}`, capture `{cap_src.get('path', '?')}` (SHA-256 "
              f"`{cap_src.get('sha256', '?')}`), reproduce with `{cap_src.get('check', '?')}`.")
        if fixture_prov.get("controller_inventory_sha256"):
            same = fixture_prov["controller_inventory_sha256"] == inputs.inventory_sha256
            w(f"- Captured at controller inventory `{fixture_prov['controller_inventory_sha256']}` "
              f"({'the current A3 inventory' if same else 'NOT the current A3 inventory ' + inputs.inventory_sha256})."
              )
        w("")
        w("| Copy | Bytes | SHA-256 | Source |")
        w("|---|---|---|---|")
        for f in fixtures:
            w(f"| `fixtures/{f['copy']}` | {f['bytes']} | `{f['sha256']}` | `{f['source']}` |")
        w("")
    w("## Reviewed findings")
    w("")
    if reviewed_rows:
        w("Generated findings marked reviewed in `overrides.json` (`reviewed`), with the decision. They are not "
          "counted as blockers; a linked open issue still is.")
        w("")
        for r in sorted(reviewed_rows, key=lambda r: (r["kind"], r["key"])):
            extra = ""
            if r.get("template"):
                extra = f" Template `{r['template']}`."
            if r.get("topics"):
                extra = " Declared instead: " + ", ".join(f"`{t}`" for t in r["topics"]) + "."
            link = f" See {r['issue']}." if r.get("issue") else ""
            w(f"- {r['kind']} `{r['key']}`: {r['decision']}{extra}{link} (finding: {r['finding']})")
    else:
        w("None.")
    w("")
    w("## Open issues")
    w("")
    if issues:
        for i in issues:
            w(f"- {i}")
    else:
        w("None.")
    w("")
    if ov.get("resolved_issues"):
        w("## Resolved issues")
        w("")
        w("Former open issues (`resolved_issues` in `overrides.json`), kept with their resolution; not counted.")
        w("")
        for i in ov["resolved_issues"]:
            w(f"- {i['id']}: **Resolved.** {i['resolution']} (Was: {i['text']})")
        w("")
    return "\n".join(L)


# ---------------------------------------------------------------------------
# Core
# ---------------------------------------------------------------------------

def build_core(inputs: Inputs, out_dir: Path, *, abi_served=None, contract_revision: str = CONTRACT_REVISION) -> dict:
    abi_served = dict(abi_served or ABI_SERVED)
    ov, ov_sha = load_overrides(out_dir, CORE)
    if not ov:
        raise GenError("capabilities/core/overrides.json is required: the core contract is designed, not inferred")
    issues: list[str] = []
    used_routes: set = set()
    routes, details = analyze_routes(inputs, CORE, ov.get("routes", {}), issues, used_routes, is_core=True,
                                     extra_ops=moved_core_ops(inputs, out_dir))
    defs = dict(ov.get("defs", {}))
    shapes = http_shapes(inputs, details, ov.get("http", {}), set(), defs)

    # Every A2 edge whose producer is core must map to a core operation, a
    # topic, an SDK type or an explicit decision.
    produced, _ = graph_edges(inputs, CORE)
    ops = ov.get("operations", {})
    legacy_ops = {}
    for method, spec in ops.items():
        if not METHOD_RE.match(method):
            raise GenError(f"core operation {method!r} is not a valid wire method")
        for sym in spec.get("legacy", []):
            legacy_ops.setdefault(sym, []).append(method)
        for flag in ("streamed", "response_stream"):
            if flag in spec and spec[flag] not in STREAM_MODES:
                raise GenError(f"core operation {method}: {flag} must be one of {list(STREAM_MODES)}")
        for part in ("request", "response"):
            if part in spec:
                defs[f"rpc.{method}.{part}"] = spec[part]
    imports_map = ov.get("imports", {})
    unmapped = ov.get("unmapped", {})
    topics = ov.get("topics", [])
    legacy_topics = core_topic_map(ov)
    edge_rows = []
    for e in sorted(produced, key=lambda e: (e["kind"], e.get("symbol") or e.get("topic") or "", e["consumer"])):
        sym = e.get("symbol") or ""
        if e["kind"] == "event":
            names = core_subscriptions(e.get("topic") or "", sym, legacy_topics)
            how = None
            if names and "*" in (e.get("topic") or ""):
                how = (f"wildcard subscription {', '.join('`' + n + '`' for n in names)} in "
                       f"{e['consumer']}'s manifest")
            elif names:
                how = f"topic `{names[0]}`"
            if e.get("topic") in unmapped:
                how = "decision: " + unmapped[e["topic"]]
        elif e["kind"] in ("rpc", "shared-state"):
            how = ", ".join(f"`{m}`" for m in legacy_ops.get(sym, [])) or None
            if how is None and sym in unmapped:
                how = "decision: " + unmapped[sym]
        else:
            module = (e.get("proposed") or "").split("#", 1)[-1].split(".", 1)[0]
            how = imports_map.get(module)
            sym = f"{module}.{sym}"
        if how is None:
            issues.append(f"A2 edge core -> {e['consumer']} {e['kind']} `{sym or e.get('topic')}` is not mapped "
                          "to a core operation, topic, SDK type or decision")
            how = "**unmapped**"
        edge_rows.append((e["kind"], sym or e.get("topic"), e["consumer"], e["source"], how))
    for t in topics:
        if not NAME_RE.match(t["topic"]):
            issues.append(f"core topic `{t['topic']}` is not a valid A4 name")
        if "schema" in t:
            defs[f"event.{t['topic']}"] = t["schema"]
        else:
            src = next((p["source"] for legacy in t.get("legacy", [])
                        for p in inputs.graph["topics"].get(legacy, []) if p["capability"] == CORE), None)
            defs[f"event.{t['topic']}"] = mark_qref(event_data_schema(inputs, src)) if src else {"type": "object"}
    known = {"$comment", "notes", "todo", "operations", "topics", "extension_points", "imports", "unmapped", "defs",
             "routes", "http", "decisions", "local_policy", "fallback_routes", "a4_4", "a4_5", "a4_6", "a4_7", "a4_8", "revisions",
             "group_notes"}
    unknown = sorted(set(ov) - known)
    if unknown:
        raise GenError(f"core/overrides.json: unknown keys {unknown}")
    points = [x["id"] for x in ov.get("extension_points", [])]
    enum = (ops.get("extensions.register", {}).get("request", {}).get("properties", {}).get("point", {})
            .get("enum"))
    if enum is not None and sorted(enum) != sorted(points):
        raise GenError(f"core/overrides.json: extensions.register point enum {sorted(enum)} differs from the "
                       f"extension points {sorted(points)}")
    minor = core_minor(ov)
    for what, items in (("decision", ov.get("decisions", [])), ("a4_4", ov.get("a4_4", [])),
                        ("a4_5", ov.get("a4_5", [])), ("a4_6", ov.get("a4_6", [])),
                        ("a4_7", ov.get("a4_7", [])), ("a4_8", ov.get("a4_8", []))):
        ids = [x["id"] for x in items]
        if len(ids) != len(set(ids)):
            raise GenError(f"core/overrides.json: duplicate {what} IDs")
    # A4.4 and A4.5 entries reference open issues of capabilities (or core decisions and
    # todos); each reference must exist, so the consolidated list cannot go stale.
    issue_owner = {i: CORE for i in core_decision_ids(ov)}
    issue_status = {i: "core" for i in issue_owner}
    for c in inputs.capabilities:
        if c == CORE:
            continue
        cov, _ = load_overrides(out_dir, c)
        for status, key in (("open", "open_issues"), ("resolved", "resolved_issues")):
            for i in cov.get(key, []):
                if issue_owner.get(i["id"], c) != c or issue_status.get(i["id"], status) != status:
                    raise GenError(f"issue ID {i['id']} is used by both {issue_owner[i['id']]} and {c}")
                issue_owner[i["id"]] = c
                issue_status[i["id"]] = status
    for key, field, what in CONTRACT_BATCHES:
        for x in ov.get(key, []):
            missing = sorted(set(x.get("issues", [])) - set(issue_owner))
            if missing:
                raise GenError(f"core/overrides.json: {key} {x['id']} references unknown issues {missing}")
            if x.get("status") not in ("resolved", "pending") or not str(x.get(field, "")).strip():
                raise GenError(f"core/overrides.json: {key} {x['id']} needs status resolved or pending and {field} "
                               f"(what {what} decided)")
    for k, spec in ov.get("local_policy", {}).items():
        if spec.get("auth", "any") not in ("any", "required", "none"):
            raise GenError(f"core/overrides.json: local_policy.{k}.auth must be any, required or none")
    fallback = []
    for fr in ov.get("fallback_routes", []):
        tmpl, _, fr_issues = normalize_path(fr["path"])
        if fr_issues or not PATH_RE.match(tmpl):
            raise GenError(f"core/overrides.json: fallback route {fr['path']} is not an A4 template")
        fallback.append({"path": tmpl, "methods": fr["methods"], "decision": fr["decision"]})
    core_legacy = {t for t, ps in inputs.graph["topics"].items() if any(p["capability"] == CORE for p in ps)}
    for t in sorted(core_legacy - set(legacy_topics) - set(unmapped)):
        issues.append(f"core-published legacy topic `{t}` has no core topic")
    unused = sorted(set(ov.get("routes", {})) - used_routes)
    if unused:
        raise GenError(f"core/overrides.json: route entries match no A3 route: {unused}")

    # reserved_routes: one entry per path template, methods merged across the
    # scope groups of that path (A4 revision 2 `{path, methods, id}`).
    by_path: dict = {}
    for r in routes:
        if PATH_RE.match(r["path"]):
            by_path.setdefault(r["path"], set()).update(r["methods"])
    reserved = [{"id": route_id(path, None), "path": path, "methods": sorted(ms, key=HTTP_METHODS.index)}
                for path, ms in sorted(by_path.items())]
    rids = [r["id"] for r in reserved]
    for r in reserved:
        if rids.count(r["id"]) > 1:
            r["id"] = f"{r['id']}.{sha256_bytes(r['path'].encode())[:6]}"
    for i, a in enumerate(reserved):
        for b in reserved[i + 1:]:
            if route_conflict(a, b):
                issues.append(f"core routes `{a['path']}` and `{b['path']}` conflict")
    core_doc = {
        "$comment": ("The core's side of org.ozma.controller-capability/1, in the shape "
                     "controller_capability.verify_set(docs, core) takes. Generated by "
                     "tools/controller_migration/manifest_gen.py; edit capabilities/core/overrides.json."),
        "a3_inventory_sha256": inputs.inventory_sha256,
        "contract": dict(abi_served),
        "contracts": [{"contract": contract_name(CORE), "major": 1, "minor": minor}],
        "topics": [{"topic": t["topic"], "major": 1} for t in sorted(topics, key=lambda t: t["topic"])],
        "reserved_routes": reserved,
        "routes": routes,
        "extension_points": ov.get("extension_points", []),
    }
    if fallback:
        core_doc["fallback_routes"] = fallback
    for fr in fallback:
        for r in reserved:
            if route_conflict(r, fr):
                raise GenError(f"core/overrides.json: fallback route {fr['path']} is also a reserved core route")
    # Core-local policy of the core's own routes (GEN-7, IDS-SESSION-OWNER): the
    # same keys as for capability routes, applied by the core to its own answers.
    policy_defs = ov.get("local_policy", {})
    by_id = {r["id"]: r for r in routes}
    core_policy: dict = {}
    for d in details:
        for k in d["local_policy"]:
            if k not in policy_defs or k == "unauthenticated" or policy_defs[k].get("per", "route") != "route":
                raise GenError(f"core/overrides.json: routes[{d['method']} {d['path']}].local_policy names {k!r}, "
                               "not a route key of local_policy")
            need = policy_defs[k].get("auth", "any")
            if need != "any" and by_id[d["route_id"]].get("auth", "required") != need:
                raise GenError(f"core: route {d['route_id']} is listed for local policy {k!r}, which needs auth {need}")
            core_policy.setdefault(k, set()).add(d["route_id"])
    if core_policy:
        core_doc["local_policy"] = {k: sorted(v) for k, v in sorted(core_policy.items())}
    schema_doc = contract_schema(CORE, inputs, defs)
    md = render_core_md(inputs, ov, core_doc, shapes, edge_rows, issues, issue_owner, issue_status,
                        abi_served=abi_served, contract_revision=contract_revision)
    return {
        "files": {"core.json": dump_json(core_doc), "contract.md": md, "contract.schema.json": dump_json(schema_doc)},
        "index": {"overrides_sha256": ov_sha, "routes": len(routes), "operations": len(details),
                  "issues": len(issues)},
        "issues": issues,
        "core": core_doc,
        "operations": sorted(ops),
        "a4_4": ov.get("a4_4", []),
        "a4_5": ov.get("a4_5", []),
        "a4_6": ov.get("a4_6", []),
        "a4_7": ov.get("a4_7", []),
        "a4_8": ov.get("a4_8", []),
        "issue_owner": issue_owner,
        "issue_status": issue_status,
        "local_policy_defs": ov.get("local_policy", {}),
    }


def render_core_md(inputs, ov, core_doc, shapes, edge_rows, issues, issue_owner=None, issue_status=None,
                   abi_served=None, contract_revision: str = CONTRACT_REVISION) -> str:
    abi_served = dict(abi_served or ABI_SERVED)
    L = []
    w = L.append
    w(f"# Core contract: `{contract_name(CORE)}` major 1")
    w("")
    w("Generated by `tools/controller_migration/manifest_gen.py` from `capabilities/core/overrides.json` "
      "(the designed operations and topics) and the A3 inventory (legacy evidence, routes, scopes). Do not edit.")
    w("")
    w(f"- A3 inventory SHA-256: `{inputs.inventory_sha256}`")
    w(f"- Contract version: `{contract_name(CORE)}` {core_doc['contracts'][0]['major']}."
      f"{core_doc['contracts'][0]['minor']} on capability ABI {core_doc['contract']['major']}."
      f"{core_doc['contract']['minor']} ({contract_revision}). A capability that requires a core method newer "
      f"than minor 0 gets that `min_minor`. The core serves ABI {abi_served['major']}.{abi_served['minor']}, so "
      "it admits manifests of contract " + ", ".join(f"1.{m}" for m in range(abi_served["minor"] + 1)) + ".")
    w("- `core.json` is the A4 `core` object: ABI, provided contracts, published topics and `reserved_routes` "
      "(path templates with methods), plus the core's own route table with scopes and auth class (input to C1).")
    w("- The core is not a capability and has no manifest. Capabilities reach it only through `rpc` to "
      f"`{contract_name(CORE)}` and through the topics below.")
    w("")
    for note in ov.get("notes", []):
        w(note)
        w("")
    for rev in ov.get("revisions", []):
        w(f"- Revision {rev['id']} (minor {rev['minor']}): {rev['text']}")
    if ov.get("revisions"):
        w("")
    w("## Pending A4 joint review (TODO)")
    w("")
    for t in ov.get("todo", []):
        w(f"- **TODO {t['id']}**: {t['text']}")
    w("")
    if ov.get("decisions"):
        w("## Decisions")
        w("")
        w("Edge and registry rules of this contract, by ID. Capabilities cite these IDs in their open issues and "
          "reviewed findings.")
        w("")
        for d in ov["decisions"]:
            w(f"### {d['id']} (minor {d.get('minor', 0)})")
            w("")
            for para in ([d["text"]] if isinstance(d["text"], str) else d["text"]):
                w(para)
                w("")
    if ov.get("local_policy"):
        w("## Core-local policy")
        w("")
        w("Local configuration of a deployment, not manifest data. `capabilities/local-policy.json` holds the "
          "entries the generated manifests need (written by `manifest_gen.py`, from route `local_policy` keys in "
          "each `overrides.json`, the `auth: none` routes and the host-provider leases); `--verify` prints them "
          "and checks that every listed route exists with the auth class the key needs.")
        w("")
        w("| Key | Shape | Route auth | Source | Meaning |")
        w("|---|---|---|---|---|")
        for k, spec in ov["local_policy"].items():
            src = "generated" if spec.get("per", "route") in ("route", "lease") else "deployment"
            w(f"| `{k}` | `{spec.get('shape', '')}` | {spec.get('auth', 'any')} | {src} | "
              f"{spec.get('description', '')} |")
        w("")
    if core_doc.get("fallback_routes"):
        w("## Fallback routes")
        w("")
        w("Answered by the core only when no loaded capability owns a matching route. They are not "
          "`reserved_routes`, so a capability may own them.")
        w("")
        for fr in core_doc["fallback_routes"]:
            w(f"- `{', '.join(fr['methods'])} {fr['path']}`: {fr['decision']}")
        w("")
    for key, field, what in reversed(CONTRACT_BATCHES):
        if not ov.get(key):
            continue
        label = what.split(",")[0]
        w(f"## {label} contract changes")
        w("")
        w("Changes to `org.ozma.controller-capability/1` or `org.ozma.capability-wire/1` that this contract or a "
          f"capability asked for, batched for {label} (plan, {label} row), and what {what} "
          "decided. A pending item keeps its interim rule as core-local behaviour.")
        w("")
        for x in ov[key]:
            q = f"queue item {x['queue']}" if x.get("queue") else "new"
            refs = ", ".join(f"{(issue_owner or {}).get(i, '?')} {i} ({(issue_status or {}).get(i, '?')})"
                             for i in x.get("issues", []))
            w(f"- **{x['id']}** ({q}, **{x['status']}**): {x['text']} {label}: {x[field]}"
              + (f" Issues: {refs}." if refs else ""))
        w("")
    w("## Operations")
    w("")
    w("Request and response schemas are `rpc.<method>.request|response` in `contract.schema.json`. "
      "Method names are the plan names (A4 revision 2 dotted grammar). Who may call: every capability that requires "
      "the core contract and lists the method in `requires[].methods` (or lists none), unless the row names "
      "capabilities (local allow-list, TODO A4-GRANT above).")
    w("")
    groups = defaultdict(list)
    for method, spec in ov.get("operations", {}).items():
        groups[spec.get("group", "other")].append((method, spec))
    unknown_groups = sorted(set(ov.get("group_notes", {})) - set(groups))
    if unknown_groups:
        raise GenError(f"core/overrides.json: group_notes for unknown operation groups {unknown_groups}")
    for group in sorted(groups):
        w(f"### {group}")
        w("")
        for para in ov.get("group_notes", {}).get(group, []):
            w(para)
            w("")
        w("| Method | Minor | Who may call | Legacy | Streams | Description |")
        w("|---|---|---|---|---|---|")
        for method, spec in sorted(groups[group]):
            legacy = ", ".join(f"`{s}`" for s in spec.get("legacy", [])) or "new"
            streams = ", ".join(f"{f} {spec[f]}" for f in ("streamed", "response_stream") if f in spec) or "-"
            w(f"| `{method}` | {spec.get('minor', 0)} | {spec.get('callers', 'any capability')} | {legacy} | "
              f"{streams} | {spec.get('description', '')} |")
        w("")
    w("## Topics published by the core")
    w("")
    w("| Topic (major 1) | Legacy topics | Description |")
    w("|---|---|---|")
    for t in sorted(ov.get("topics", []), key=lambda t: t["topic"]):
        w(f"| `{t['topic']}` | {', '.join('`' + x + '`' for x in t.get('legacy', [])) or 'new'} | "
          f"{t.get('description', '')} |")
    w("")
    w("## Extension points")
    w("")
    for x in core_doc["extension_points"]:
        w(f"### `{x['id']}` (minor {x.get('minor', 0)})")
        w("")
        w(x["description"])
        w("")
        for k in ("contributes", "contributor", "legacy", "failure", "policy"):
            if k in x:
                w(f"- {k.capitalize()}: {x[k] if isinstance(x[k], str) else ', '.join('`' + v + '`' for v in x[k])}")
        w("")
    w("## A2 edges from core, and how each is served")
    w("")
    w("| Kind | Legacy symbol or topic | Consumer | Source | Served by |")
    w("|---|---|---|---|---|")
    for kind, sym, consumer, src, how in edge_rows:
        w(f"| {kind} | `{sym}` | {consumer} | `{src}` | {how} |")
    w("")
    w("## Core routes")
    w("")
    w("These stay in the core; `reserved_routes` in `core.json` lists their path templates and methods, one "
      "entry per path. `auth none` means the legacy middleware lets the request through without a user "
      "credential (A4 revision 2 `auth: none`). A core route ending in a tail (`{name:path}`) reserves its whole "
      "subtree for its methods.")
    w("")
    if core_doc.get("local_policy"):
        w("Core-local policy of the core's own routes (`local_policy` in `core.json`): the same keys as for "
          "capability routes, applied by the core to its own answers (for example the `ozma_session` cookie rules "
          "on `set_cookie` and `set_cookie_insecure` routes). They are not in `capabilities/local-policy.json`, "
          "which lists capability routes. "
          + "; ".join(f"`{k}`: " + ", ".join(f"`{i}`" for i in ids) for k, ids in core_doc["local_policy"].items())
          + ".")
        w("")
    w("| Method | Path | Scope | Basis |")
    w("|---|---|---|---|")
    for s in shapes:
        d = s["detail"]
        cls = "auth none" if d["auth"] == "none" else (d["scope"] or "unresolved")
        cls += "".join(f", {k}={d['override'][k]}" for k in ROUTE_ABI11_FIELDS if k in d["override"])
        cls += "".join(f", local policy {k}" for k in d["local_policy"])
        w(f"| {d['method']} | `{d['tpath']}` | {cls} | {'; '.join(d['basis'])} |")
    w("")
    w("## Open issues")
    w("")
    for i in issues or ["None."]:
        w(f"- {i}")
    w("")
    return "\n".join(L)


# ---------------------------------------------------------------------------
# Cross-capability checks (for --report and --all)
# ---------------------------------------------------------------------------

def cross_checks(results: dict) -> list[tuple[str, str]]:
    """Set rules of A4 revision 2 across the generated capabilities: route
    conflicts (same shape and method, or inside a core tail), one publisher per
    topic, exact subscriptions with a publisher, and required methods that the
    provider declares. Returns (capability, finding) pairs."""
    out = []
    reserved = results[CORE]["core"]["reserved_routes"] if CORE in results else []
    core_topics = {t["topic"] for t in results[CORE]["core"]["topics"]} if CORE in results else set()
    core_ops = set(results[CORE].get("operations", [])) if CORE in results else set()
    caps = sorted(c for c in results if c != CORE)
    owned = []
    for cap in caps:
        for r in results[cap]["manifest"]["routes"]:
            for c in reserved:
                if core_conflict(c, r):
                    out.append((cap, f"route `{r['id']}` `{r['path']}` conflicts with core route `{c['path']}` "
                                     f"{c['methods']}"))
            for owner, o in owned:
                if route_conflict(o, r):
                    out.append((cap, f"route `{r['id']}` `{r['path']}` conflicts with {owner} route `{o['id']}` "
                                     f"`{o['path']}`"))
        owned += [(cap, r) for r in results[cap]["manifest"]["routes"]]
    publishers = {t: CORE for t in core_topics}
    for cap in caps:
        for t in results[cap]["manifest"]["events"]["publish"]:
            if t["topic"] in publishers:
                out.append((cap, f"topic `{t['topic']}` is also published by {publishers[t['topic']]}"))
            publishers.setdefault(t["topic"], cap)
    for cap in caps if CORE in results else []:
        for t in results[cap]["manifest"]["events"]["subscribe"]:
            if not t["topic"].endswith(".*") and t["topic"] not in publishers:
                out.append((cap, f"subscribes to `{t['topic']}`, which nothing in the generated set publishes"))
    provided = {CORE: core_ops} if CORE in results else {}
    for cap in caps:
        provided[cap] = {r["method"] for r in results[cap].get("rpc_rows", [])}
    for cap in caps:
        for r in results[cap]["manifest"]["requires"]:
            dep = r["contract"][len(CONTRACT_PREFIX) + 1:]
            if dep in provided:
                missing = sorted(set(r.get("methods", [])) - provided[dep])
                if missing:
                    out.append((cap, f"requires methods {', '.join('`' + m + '`' for m in missing)} that "
                                     f"`{r['contract']}` does not declare"))
    return out


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

BLOCKER_KINDS = [
    # Open issues first: their text mentions topics, scopes or auth none, which
    # would otherwise classify them as generated findings of those kinds.
    ("reviewed", "Open issues (overrides.json)", lambda i: bool(re.match(r"^[A-Z0-9]+-[A-Z0-9-]+: ", i))),
    ("scope", "Unresolved scopes", lambda i: "scope unresolved" in i or "scope argument" in i),
    ("auth", "Auth none needing a decision", lambda i: "auth none" in i or "node credential" in i),
    ("rpc", "Unresolved RPC signatures", lambda i: i.startswith("RPC `")),
    ("requires", "Requirements without a method list", lambda i: i.startswith("requires `") or "requires methods" in i),
    ("conflict", "Route conflicts", lambda i: "conflict" in i),
    ("tail", "Mid-path `:path` parameters", lambda i: "mid-path" in i),
    ("events", "Events", lambda i: "topic" in i or "subscri" in i),
    ("other", "Other", lambda i: True),
]


def blocker_kind(issue: str) -> str:
    return next(k for k, _, test in BLOCKER_KINDS if test(issue))


def blockers_md(inputs: Inputs, results: dict, cross: list) -> str:
    """Unresolved items per capability, from one generation run, and the
    contract changes batched for A4.4 and A4.5, consolidated from every open issue."""
    per = {cap: list(res["issues"]) for cap, res in results.items()}
    for cap, finding in cross:
        per.setdefault(cap, []).append(finding)
    L = []
    w = L.append
    w("# Capability contract blockers")
    w("")
    w("Generated by `tools/controller_migration/manifest_gen.py --all --out <tmp> --blockers capabilities/BLOCKERS.md` "
      f"from a trial generation of every A3 capability against {CONTRACT_REVISION}; do not "
      "edit. It lists only unresolved items: generated findings that no `overrides.json` marks as reviewed, "
      "cross-capability findings, and the open issues each `overrides.json` records. Reviewed findings and their "
      "decisions are listed in each capability's `contract.md` (*Reviewed findings*), resolved issues under "
      "*Resolved issues*; neither is counted here. The local policy the manifests need (unauthenticated write "
      "routes, host-provider leases, credential routes, browser-session and optional browser-session, set-cookie "
      "and plain-http cookie routes) is in "
      f"`capabilities/{LOCAL_POLICY_FILE}`.")
    w("")
    w(f"- A3 inventory SHA-256: `{inputs.inventory_sha256}`")
    reviewed = sorted(c for c in results if (CAPS_DIR / c / "overrides.json").exists())
    w(f"- Reviewed with `overrides.json`: {', '.join('`' + c + '`' for c in reviewed)}")
    drafts = sorted(c for c in results if c in DRAFT_CAPS)
    if drafts:
        w(f"- Inventory drafts (generator output only, no review): {', '.join('`' + c + '`' for c in drafts)}")
    n_reviewed = sum(len(r.get("reviewed", [])) for r in results.values())
    n_resolved = sum(len(r.get("resolved_issues", [])) for r in results.values())
    w(f"- Unresolved: {sum(len(v) for v in per.values())} in {sum(1 for v in per.values() if v)} of {len(results)} "
      f"directories; reviewed findings not counted: {n_reviewed}; resolved issues not counted: {n_resolved}")
    abi14 = sorted(c for c, r in results.items() if c != CORE and r["manifest"]["contract"]["minor"] >= 4)
    abi13 = sorted(c for c, r in results.items() if c != CORE and r["manifest"]["contract"]["minor"] == 3)
    abi12 = sorted(c for c, r in results.items() if c != CORE and r["manifest"]["contract"]["minor"] == 2)
    abi11 = sorted(c for c, r in results.items() if c != CORE and r["manifest"]["contract"]["minor"] == 1)
    for status, label in (("impl", "R-x.impl delivered"), ("in-progress", "R-x.impl in progress")):
        ports = sorted(c for c, r in results.items() if (r.get("port") or {}).get("status") == status)
        w(f"- Ports, {label} ({len(ports)}): "
          + (", ".join(f"`{c}` (`{results[c]['port']['commit']}`)" for c in ports) or "none"))
    w(f"- Contract ABI 1.4 ({len(abi14)}): {', '.join('`' + c + '`' for c in abi14) or 'none'}")
    w(f"- Contract ABI 1.3 ({len(abi13)}): {', '.join('`' + c + '`' for c in abi13) or 'none'}")
    w(f"- Contract ABI 1.2 ({len(abi12)}): {', '.join('`' + c + '`' for c in abi12) or 'none'}")
    w(f"- Contract ABI 1.1 ({len(abi11)}): {', '.join('`' + c + '`' for c in abi11) or 'none'}; the others stay 1.0")
    w("")
    kinds = [(k, title) for k, title, _ in BLOCKER_KINDS[1:-1] + BLOCKER_KINDS[:1] + BLOCKER_KINDS[-1:]]
    w("| Capability | Routes | " + " | ".join(title for _, title in kinds) + " | Unresolved | Reviewed (not counted) |")
    w("|---|---|" + "---|" * (len(kinds) + 2))
    order = [CORE] + sorted(c for c in results if c != CORE) if CORE in results else sorted(results)
    for cap in order:
        counts = defaultdict(int)
        for i in per.get(cap, []):
            counts[blocker_kind(i)] += 1
        w(f"| `{cap}` | {results[cap]['index']['routes']} | " + " | ".join(str(counts[k] or "") for k, _ in kinds)
          + f" | {len(per.get(cap, []))} | {len(results[cap].get('reviewed', [])) or ''} |")
    w("")
    libs = {}
    for cap in order:
        for lib in results[cap].get("libraries", []):
            libs.setdefault(lib["name"], lib)
    if libs:
        w("## Library edges")
        w("")
        w("Shared libraries declared in `overrides.json` (`libraries`). A library edge is a build dependency: it is "
          "not a contract requirement, needs no provider loaded or served, and is not part of the load order. A "
          "replaced A3 contract dependency is dropped only when every A3 reason for it is a use of the library API "
          "(evidence in the consumer's `contract.md`, *Libraries*).")
        w("")
        w("| Library | Owner | Consumers | Python reference (A3 owner) | Replaced contract dependency | Dropped |")
        w("|---|---|---|---|---|---|")
        for name, lib in sorted(libs.items()):
            src = lib.get("python_source", {})
            edges = [(c, e) for c in order for e in results[c].get("library_edges", []) if e["library"] == name]
            replaced = ", ".join(f"`{c}` -> `{e['provider']}`" for c, e in edges) or "none"
            dropped = ", ".join(
                ("yes" if contract_name(e["provider"]) not in {r["contract"] for r in results[c]["manifest"]["requires"]}
                 else "**no**") for c, e in edges) or "-"
            w(f"| `{name}` | `{lib['owner']}` | {', '.join('`' + c + '`' for c in lib['consumers'])} | "
              f"{', '.join('`' + m + '`' for m in src.get('modules', [])) or '-'} (`{src.get('owner', '-')}`) | "
              f"{replaced} | {dropped} |")
        w("")
        for name, lib in sorted(libs.items()):
            others = [c for c in lib["consumers"] if c != lib["owner"]]
            w(f"- `{lib['owner']}` → `{name}`" + "".join(f" ← `{c}`" for c in others))
        w("")
    for cap in order:
        items = per.get(cap, [])
        if not items:
            continue
        w(f"## `{cap}`")
        w("")
        for k, title in kinds:
            rows = [i for i in items if blocker_kind(i) == k]
            if not rows:
                continue
            w(f"{title}:")
            w("")
            for i in rows:
                w(f"- {i}")
            w("")
    core_res = results.get(CORE, {})
    owner = core_res.get("issue_owner", {})
    status = core_res.get("issue_status", {})
    for key, field, what in reversed(CONTRACT_BATCHES):
        label = what.split(",")[0]
        items = core_res.get(key, [])
        if not items:
            continue
        w(f"## Contract changes ({label})")
        w("")
        w("Consolidated from the open issues of every capability and the core's pending items "
          f"(`{key}` in `core/overrides.json`, which must reference existing issue IDs, open or resolved), with what "
          f"{what} decided. Each change lists the issues that needed it and their state now: "
          f"`resolved` (in that capability's *Resolved issues*), `open` (still counted above, for work {label} does "
          "not cover) or `core` (a core decision or todo).")
        w("")
        done = [x["id"] for x in items if x.get("status") == "resolved"]
        pending = [x["id"] for x in items if x.get("status") != "resolved"]
        w(f"- Resolved by {label}: {len(done)} of {len(items)} ({', '.join(done) or 'none'}).")
        w(f"- Pending: {', '.join(pending) or 'none'}.")
        w("")
        for x in items:
            q = f"{label} queue item {x['queue']}" if x.get("queue") else f"new for {label}"
            w(f"### {x['id']} ({q}): {'resolved by ' + label if x.get('status') == 'resolved' else 'pending'}")
            w("")
            w(x["text"])
            w("")
            w(f"{label}: {x.get(field, '')}")
            w("")
            if x.get("issues"):
                w("Needed by: " + ", ".join(f"`{owner.get(i, '?')}` {i} ({status.get(i, '?')})" for i in x["issues"])
                  + ".")
                w("")
    return "\n".join(L)


def build(inputs: Inputs, cap: str, out_dir: Path, *, media_abi16_candidate: bool = False) -> dict:
    if cap == CORE:
        if media_abi16_candidate:
            return build_core(inputs, out_dir, abi_served=CANDIDATE_ABI_SERVED,
                              contract_revision=CANDIDATE_CONTRACT_REVISION)
        return build_core(inputs, out_dir)
    return build_capability(inputs, cap, out_dir, media_abi16_candidate=media_abi16_candidate)


def index_entry(inputs: Inputs, res: dict) -> dict:
    entry = dict(res["index"])
    entry["a3_inventory_sha256"] = inputs.inventory_sha256
    entry["a3_inputs_sha256"] = inputs.input_sha256
    entry["generator_sha256"] = sha256_file(SELF)
    entry["middleware_sha256"] = inputs.middleware.funcs_sha256
    entry["outputs_sha256"] = {name: sha256_bytes(text.encode()) for name, text in sorted(res["files"].items())}
    return entry


def read_index(out_dir: Path) -> dict:
    p = out_dir / "index.json"
    return json.loads(p.read_text()) if p.exists() else {}


def index_doc(entries: dict) -> dict:
    return {
        "$comment": "Provenance of generated capability contracts. Written by tools/controller_migration/manifest_gen.py.",
        "schema": "ozma.controller-migration.capability-index/1",
        "capabilities": dict(sorted(entries.items())),
    }


def manifest_file(cap: str) -> str:
    return "manifest.draft.json" if cap in DRAFT_CAPS else "manifest.json"


def load_manifest_doc(out_dir: Path, cap: str) -> dict | None:
    p = out_dir / cap / manifest_file(cap)
    return json.loads(p.read_text()) if p.exists() else None


def route_policy(docs) -> dict:
    """Local policy for auth none routes: every capability that declares auth none routes,
    with the IDs of its unauthenticated write routes (A4 revision 2)."""
    policy = {}
    for doc in docs:
        m = doc["manifest"]
        none = [r for r in m["routes"] if r.get("auth") == "none"]
        if none:
            policy[m["id"]] = {"write_routes": sorted(r["id"] for r in none if unauthenticated_write(r))}
    return {"unauthenticated": dict(sorted(policy.items()))}


def host_lease_policy(docs) -> dict:
    """Local policy `host_leases` (revision 4): each capability's host-network and
    host-service lease IDs, which a set is admitted with only when listed."""
    out = {}
    for doc in docs:
        m = doc["manifest"]
        ids = sorted(r["id"] for r in m.get("resources", []) if r["kind"] in HOST_LEASE_KINDS)
        if ids:
            out[m["id"]] = ids
    return dict(sorted(out.items()))


def credential_route_policy(docs, field: str = "credential") -> dict:
    """Local policy `credential_routes` (revision 5) or `browser_session_optional`
    (revision 7): each capability's routes that declare `field`, which a set is
    admitted with only when listed."""
    out = {}
    for doc in docs:
        m = doc["manifest"]
        ids = sorted(r["id"] for r in m["routes"] if field in r)
        if ids:
            out[m["id"]] = ids
    return dict(sorted(out.items()))


def local_policy(docs, entries: dict, keys) -> dict:
    """Core-local policy the given manifests need: `unauthenticated` from their
    auth none routes, `host_leases` from their host-provider leases,
    `credential_routes` and `browser_session_optional` from the route fields
    `credential` and `browser_session`, and each other key from
    the route `local_policy` entries recorded in index.json at generation."""
    out = route_policy(docs)
    ids = {d["manifest"]["id"] for d in docs}
    for k, spec in keys.items():
        if k == "host_leases":
            out[k] = host_lease_policy(docs)
            continue
        if k in POLICY_FROM_FIELD:
            out[k] = credential_route_policy(docs, POLICY_FROM_FIELD[k])
            continue
        if k == "unauthenticated" or spec.get("per", "route") != "route":
            continue
        out[k] = {cap: list(e["local_policy"][k]) for cap, e in sorted(entries.items())
                  if cap in ids and k in e.get("local_policy", {})}
    return out


def local_policy_doc(policy: dict) -> dict:
    return {"$comment": ("Core-local policy entries the generated manifests need. Written by "
                         "tools/controller_migration/manifest_gen.py from the manifests (auth none routes, "
                         "host-provider leases, credential routes, optional browser session routes) and the "
                         "route local_policy keys in each overrides.json; see core/contract.md, Core-local policy. "
                         "A deployment's real policy is its own configuration; do not edit."),
            "schema": "ozma.controller-migration.local-policy/1", **policy}


def core_policy_keys(out_dir: Path) -> dict:
    ov, _ = load_overrides(out_dir, CORE)
    return ov.get("local_policy", {})


def full_local_policy(out_dir: Path) -> dict | None:
    """The policy for every manifest in index.json, or None if one is missing."""
    entries = read_index(out_dir).get("capabilities", {})
    docs = []
    for cap in sorted(entries):
        if cap == CORE:
            continue
        doc = load_manifest_doc(out_dir, cap)
        if doc is None:
            return None
        docs.append(doc)
    return local_policy_doc(local_policy(docs, entries, core_policy_keys(out_dir)))


def _outside_repo(path: Path) -> bool:
    try:
        path.resolve().relative_to(REPO.resolve())
        return False
    except ValueError:
        return True


def check_media_abi16_candidate_out(out_dir: Path) -> None:
    """The candidate switch writes only to an isolated directory outside the
    repository; never to capabilities/ or another tracked tree."""
    if not _outside_repo(out_dir):
        raise GenError("--media-abi16-candidate requires --out outside the repository")
    if out_dir.exists():
        if not out_dir.is_dir():
            raise GenError("--media-abi16-candidate --out must be an absent or empty directory path")
        if any(out_dir.iterdir()):
            raise GenError("--media-abi16-candidate --out must be absent or empty (isolated candidate output)")


def validate_media_abi16_candidate_args(args, out_dir: Path) -> None:
    if args.all or args.check or args.report or args.verify or args.blockers:
        raise GenError("--media-abi16-candidate is a generation-only switch: use --cap media --out DIR")
    if not args.cap or "media" not in args.cap:
        raise GenError("--media-abi16-candidate requires --cap media")
    extra = sorted(set(args.cap) - {"media", CORE})
    if extra:
        raise GenError("--media-abi16-candidate supports only --cap media (not "
                       + ", ".join(repr(c) for c in extra) + ")")
    check_media_abi16_candidate_out(out_dir)


def select(inputs: Inputs, args) -> list[str]:
    if args.all:
        return [CORE] + [c for c in inputs.capabilities if c != CORE]
    if args.cap:
        for c in args.cap:
            if c != CORE and c not in inputs.capabilities:
                raise GenError(f"unknown capability {c!r}; A3 has {inputs.capabilities}")
        return list(dict.fromkeys(args.cap))
    if args.check or args.verify:
        idx = read_index(Path(args.out))
        return list(idx.get("capabilities", {})) or [CORE]
    raise GenError("give --cap ID (repeatable) or --all")


def route_classes(manifest: dict) -> dict:
    """(path, method) -> scope or `auth none`, for comparing two generations."""
    return {(r["path"], m): ("auth none" if r.get("auth") == "none" else r.get("scope"))
            for r in manifest["routes"] for m in r["methods"]}


def cmd_generate(inputs, caps, out_dir: Path, write: bool, blockers: Path | None = None,
                 *, media_abi16_candidate: bool = False) -> int:
    if media_abi16_candidate:
        check_media_abi16_candidate_out(out_dir)
        if not write or "media" not in caps or any(c not in (CORE, "media") for c in caps):
            raise GenError("--media-abi16-candidate is generation-only for --cap media")
    if inputs.middleware.changed:
        raise GenError(f"middleware scope functions changed: {inputs.middleware.changed}; review manifest_gen.py "
                       "scope derivation and update MIDDLEWARE_SHA256")
    idx = read_index(out_dir).get("capabilities", {})
    results = {}
    changes, redundant = [], []
    for cap in caps:
        res = build(inputs, cap, out_dir, media_abi16_candidate=media_abi16_candidate)
        results[cap] = res
        if cap != CORE:
            previous = load_manifest_doc(out_dir, cap)
            if previous is not None:
                old, new = route_classes(previous["manifest"]), route_classes(res["manifest"])
                for pair in sorted(set(old) | set(new), key=lambda p: (p[0], p[1])):
                    if old.get(pair) != new.get(pair):
                        changes.append(f"{cap}: {pair[1]} {pair[0]}: {old.get(pair, 'no route')} -> "
                                       f"{new.get(pair, 'no route')}")
            redundant += [f"{cap}: {r}" for r in res.get("redundant", [])]
        if write:
            d = out_dir / cap
            d.mkdir(parents=True, exist_ok=True)
            for name, text in res["files"].items():
                (d / name).write_text(text, encoding="utf-8")
            idx[cap] = index_entry(inputs, res)
        gate = res["index"]
        print(f"{cap}: routes={gate['routes']} operations={gate['operations']} issues={gate['issues']}"
              + ("" if cap == CORE else f" reviewed={gate['reviewed']} route_set_equal={gate['route_set_equal']}")
              + (f" excluded_dead={gate['excluded_dead']}" if gate.get("excluded_dead") else "")
              + (" (inventory draft: manifest.draft.json only)" if cap in DRAFT_CAPS else ""))
        for i in res["issues"]:
            print(f"  - {i}")
    if write:
        (out_dir / "index.json").write_text(dump_json(index_doc(idx)), encoding="utf-8")
        policy = full_local_policy(out_dir)
        if policy is not None:
            (out_dir / LOCAL_POLICY_FILE).write_text(dump_json(policy), encoding="utf-8")
            print(f"local policy written to {rel(out_dir / LOCAL_POLICY_FILE)}")
    print(f"route scope changes against the previous output: {len(changes)}")
    for c in changes:
        print(f"  - {c}")
    print(f"route overrides equal to the derived scope (redundant): {len(redundant)}")
    for r in redundant:
        print(f"  - {r}")
    cross = cross_checks(results)
    if cross:
        print(f"cross-capability findings: {len(cross)}")
        for cap, c in cross[:400]:
            print(f"  - {cap}: {c}")
    if blockers is not None:
        blockers.write_text(blockers_md(inputs, results, cross), encoding="utf-8")
        print(f"blockers written to {rel(blockers)}")
    return 0


def cmd_check(inputs, caps, out_dir: Path) -> int:
    problems, notes = [], []
    live = live_inventory_sha256()
    if live != inputs.inventory_sha256:
        problems.append(f"controller tree changed since A3 (live {live[:12]} != A3 {inputs.inventory_sha256[:12]}); "
                        "rerun the A3 generators, then this one")
    if inputs.middleware.changed:
        problems.append(f"middleware scope functions changed: {inputs.middleware.changed}")
    idx = read_index(out_dir).get("capabilities", {})
    for cap in caps:
        entry = idx.get(cap)
        if entry is None:
            problems.append(f"{cap}: not in index.json")
            continue
        if entry.get("a3_inventory_sha256") != inputs.inventory_sha256:
            problems.append(f"{cap}: generated from A3 inventory {entry.get('a3_inventory_sha256', '?')[:12]}, "
                            f"A3 is now {inputs.inventory_sha256[:12]}")
        if entry.get("a3_inputs_sha256") != inputs.input_sha256:
            problems.append(f"{cap}: A3 input files changed")
        try:
            res = build(inputs, cap, out_dir)
        except GenError as error:
            problems.append(f"{cap}: {error}")
            continue
        for name, text in res["files"].items():
            p = out_dir / cap / name
            if not p.exists() or p.read_text(encoding="utf-8") != text:
                problems.append(f"{cap}: {name} is stale")
        if index_entry(inputs, res) != entry:
            problems.append(f"{cap}: index.json entry is stale")
        if cap != CORE and not res["index"]["route_set_equal"]:
            problems.append(f"{cap}: route set differs from A3 ownership")
        if res["index"].get("moved_to_core"):
            notes.append(f"{cap}: route set equals A3 ownership minus operations the core serves "
                         f"{res['index']['moved_to_core']} (overrides.json core_routes)")
        if res["index"].get("new_routes"):
            notes.append(f"{cap}: new routes without a legacy handler {res['index']['new_routes']} "
                         "(overrides.json new_routes)")
        if res["index"].get("excluded_dead"):
            notes.append(f"{cap}: route set equals A3 ownership minus declared dead handlers "
                         f"{res['index']['excluded_dead']} (overrides.json dead_routes)")
    if idx:
        policy = full_local_policy(out_dir)
        p = out_dir / LOCAL_POLICY_FILE
        if policy is None:
            problems.append(f"{LOCAL_POLICY_FILE}: a manifest listed in index.json is missing")
        elif not p.exists() or p.read_text(encoding="utf-8") != dump_json(policy):
            problems.append(f"{LOCAL_POLICY_FILE} is stale")
    for p in problems:
        print(f"stale: {p}")
    for n in notes:
        print(f"note: {n}")
    if not problems:
        print(f"up to date: {', '.join(caps)} (A3 inventory {inputs.inventory_sha256[:12]})")
    return 1 if problems else 0


def closure(start: list[str], docs: dict, core: dict) -> tuple[list[str], list[str], list[str]]:
    """The set a capability needs to load: itself, the providers of its
    requirements and the publishers of its exact subscriptions, transitively.
    Returns (members in order, added members, unmet items)."""
    providers = {(c["contract"], c["major"]): CORE for c in core["contracts"]}
    publishers = {(t["topic"], t["major"]): CORE for t in core["topics"]}
    for cap, doc in sorted(docs.items()):
        for p in doc["manifest"]["provides"]:
            providers.setdefault((p["contract"], p["major"]), cap)
        for t in doc["manifest"]["events"]["publish"]:
            publishers.setdefault((t["topic"], t["major"]), cap)
    members, queue, unmet = [], list(start), []
    while queue:
        cap = queue.pop(0)
        if cap in members:
            continue
        members.append(cap)
        m = docs[cap]["manifest"]
        needs = [("requires", (r["contract"], r["major"]), providers) for r in m["requires"]]
        needs += [("subscribes to", (t["topic"], t["major"]), publishers) for t in m["events"]["subscribe"]
                  if not t["topic"].endswith(".*")]
        for what, key, table in needs:
            owner = table.get(key)
            if owner is None:
                unmet.append(f"{cap} {what} {key[0]}/{key[1]}: no generated manifest provides it")
            elif owner != CORE and owner not in members and owner not in queue:
                queue.append(owner)
    added = [c for c in members if c not in start]
    return members, added, sorted(set(unmet))


def cmd_verify(caps, out_dir: Path, sdk: Path, keep: bool, with_closure: bool = False) -> int:
    """K-x gate against the A4 checker. Signs temporary copies in /tmp only.

    Returns 0 if every member and the set pass, 1 on any failure, 3 if the
    members pass but the set is incomplete (a provider or publisher has no
    generated manifest), so the set rules could not be checked."""
    import importlib.util
    import subprocess
    import tempfile

    tool = sdk / "tools" / "controller_capability.py"
    golden = json.loads((sdk / "conformance" / "golden" / "controller-capability-v1.json").read_text())
    spec = importlib.util.spec_from_file_location("a4_controller_capability", tool)
    a4 = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(a4)
    key_id = "pq-2025"
    test_key = golden["test_keys"][key_id]
    trusted = golden["trust"][key_id]
    seeds = [bytes.fromhex(s) for s in test_key["seeds_hex"]]
    if hasattr(a4, "evaluate_signatures"):
        # A4.3 keys the trust store by (algorithm, key_id).
        trust = {(trusted["algorithm"], key_id): bytes.fromhex(trusted["public_key_hex"])}
    else:
        trust = {key_id: (trusted["algorithm"], bytes.fromhex(trusted["public_key_hex"]))}
    print(f"A4 checker: {tool}")
    core = json.loads((out_dir / CORE / "core.json").read_text())
    entries = read_index(out_dir).get("capabilities", {})
    available = {}
    for cap in entries:
        if cap != CORE and (doc := load_manifest_doc(out_dir, cap)) is not None:
            available[cap] = doc
    requested = [c for c in caps if c != CORE]
    for cap in requested:
        if cap not in available:
            raise GenError(f"{cap}: no generated {manifest_file(cap)} under {rel(out_dir)}; generate it first")
    unmet: list[str] = []
    if with_closure and requested:
        members, added, unmet = closure(requested, available, core)
        print(f"closure of {', '.join(requested)}: {len(members)} manifests; added "
              f"{', '.join(added) if added else 'none'} (transitive providers and exact-subscription publishers)")
    else:
        members = requested
    tmp = Path(tempfile.mkdtemp(prefix="ozma-k-gate-", dir="/tmp"))
    failures, signed = 0, []

    def short(error) -> str:
        return (str(error).strip().splitlines() or ["?"])[0][:240]

    try:
        from jsonschema import Draft202012Validator
    except ImportError:  # pragma: no cover - the A4 checker needs it anyway
        Draft202012Validator = None
    for cap in ([CORE] if CORE in caps or with_closure else []) + members:
        schema_path = out_dir / cap / "contract.schema.json"
        if Draft202012Validator is not None and schema_path.exists() and cap not in DRAFT_CAPS:
            try:
                Draft202012Validator.check_schema(json.loads(schema_path.read_text()))
                print(f"{cap}: contract.schema.json is a valid 2020-12 schema")
            except Exception as error:  # noqa: BLE001
                print(f"{cap}: FAIL contract.schema.json {short(error)}")
                failures += 1
    for cap in members:
        src = available[cap]
        label = f"{cap} (inventory draft)" if cap in DRAFT_CAPS else cap
        if "signatures" in src:
            print(f"{label}: FAIL source manifest carries signatures")
            failures += 1
            continue
        doc = dict(src, signatures=[])
        a4.sign(doc, test_key["algorithm"], key_id, seeds)
        path = tmp / f"{cap}.signed.json"
        path.write_text(json.dumps(doc, indent=2))
        run = subprocess.run([sys.executable, str(tool), "verify", str(path)], capture_output=True, text=True)
        cli_ok = run.returncode == 0 and run.stdout.strip() == "ok"
        cli_msg = "ok" if cli_ok else "FAIL " + ((run.stderr.strip().splitlines() or [run.stdout.strip()])[-1])[:240]
        try:
            counted = a4.admit(doc, trust, a4.DEFAULT_POLICY, verify=a4.crypto_verify)
            admit_msg = "ok" if len(counted) == 1 else "FAIL"
        except Exception as error:  # noqa: BLE001 - report every failure
            admit_msg = "FAIL " + short(error)
        tampered = copy.deepcopy(doc)
        tampered["manifest"]["version"] = tampered["manifest"]["version"] + "-tampered"
        try:
            a4.admit(tampered, trust, a4.DEFAULT_POLICY, verify=a4.crypto_verify)
            tamper_rejected = False
        except Exception:  # noqa: BLE001
            tamper_rejected = True
        unsigned_rejected = False
        try:
            a4.verify_manifest(src)
        except Exception:  # noqa: BLE001
            unsigned_rejected = True
        print(f"{label}: checker={cli_msg}; ml-dsa-65 admit={admit_msg}; tampered-rejected={tamper_rejected}; "
              f"unsigned-source-rejected={unsigned_rejected}")
        failures += (not cli_ok) + (admit_msg != "ok") + (not tamper_rejected) + (not unsigned_rejected)
        if cli_ok:
            signed.append(doc)
    keys = core_policy_keys(out_dir)
    policy = local_policy(signed, entries, keys)
    print("local policy entries for this set:")
    for k in ["unauthenticated"] + [k for k in keys if k != "unauthenticated"]:
        if k in policy:
            print(f"  {k}: {json.dumps(policy.get(k, {}), sort_keys=True)}")
        else:
            print(f"  {k}: deployment-defined ({keys[k].get('shape', '')}), not generated")
    by_id = {d["manifest"]["id"]: {r["id"]: r for r in d["manifest"]["routes"]} for d in signed}
    for k in keys:
        if k in ("unauthenticated", "host_leases", "credential_routes") or k not in policy:
            continue
        need = keys[k].get("auth", "any")
        for cap, ids in policy.get(k, {}).items():
            for rid in ids:
                r = by_id.get(cap, {}).get(rid)
                if r is None or (need != "any" and r.get("auth", "required") != need):
                    print(f"local policy {k}: FAIL {cap} route {rid} is missing or not auth {need}")
                    failures += 1
    if not with_closure and set(members) == set(available):
        full = full_local_policy(out_dir)
        p = out_dir / LOCAL_POLICY_FILE
        ok = full is not None and p.exists() and p.read_text(encoding="utf-8") == dump_json(full)
        print(f"{rel(p)}: {'matches the full set' if ok else 'FAIL stale or missing; regenerate'}")
        failures += not ok
    if unmet:
        print(f"set INCOMPLETE (not a member failure): {len(unmet)} unmet")
        for u in unmet:
            print(f"  - {u}")
    elif signed and len(signed) == len(members):
        try:
            order = a4.verify_set(signed, core, {k: v for k, v in policy.items()})
            print(f"set of {len(signed)}: ok against {rel(out_dir / CORE / 'core.json')}, load order {order}")
        except Exception as error:  # noqa: BLE001
            print(f"set of {len(signed)}: FAIL {short(error)}")
            failures += 1
    elif members:
        print("set: not checked, a member failed")
    if keep:
        print(f"signed copies kept in {tmp}")
    else:
        for p in tmp.iterdir():
            p.unlink()
        tmp.rmdir()
    if failures:
        return 1
    return 3 if unmet else 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    ap.add_argument("--cap", action="append", help="capability ID (repeatable); 'core' for the core contract")
    ap.add_argument("--all", action="store_true", help="every A3 capability plus core")
    ap.add_argument("--check", action="store_true", help="exit 1 if outputs or A3 inputs are stale")
    ap.add_argument("--report", action="store_true", help="print issues only, write nothing")
    ap.add_argument("--verify", action="store_true", help="run the A4 gate on signed temporary copies")
    ap.add_argument("--sdk", default=str(DEFAULT_SDK), help="A4 SDK worktree for --verify")
    ap.add_argument("--keep", action="store_true", help="with --verify, keep the signed copies in /tmp")
    ap.add_argument("--out", default=str(CAPS_DIR), help="output directory (default capabilities/)")
    ap.add_argument("--blockers", help="also write the remaining blockers per capability as Markdown to this file")
    ap.add_argument("--media-abi16-candidate", action="store_true",
                    help="candidate-only ABI 1.6 ordered credentials for --cap media; requires isolated --out outside "
                         "the repository (default ABI is unchanged)")
    args = ap.parse_args(argv)
    out_dir = Path(args.out).resolve()
    try:
        if args.media_abi16_candidate:
            validate_media_abi16_candidate_args(args, out_dir)
            inputs = Inputs()
            return cmd_generate(inputs, [CORE, "media"], out_dir, write=True, media_abi16_candidate=True)
        if args.verify:
            caps = (list(read_index(out_dir).get("capabilities", {})) if args.all or not args.cap
                    else list(dict.fromkeys(args.cap)))
            return cmd_verify(caps, out_dir, Path(args.sdk), args.keep, with_closure=bool(args.cap) and not args.all)
        inputs = Inputs()
        caps = select(inputs, args)
        if args.check:
            return cmd_check(inputs, caps, out_dir)
        return cmd_generate(inputs, caps, out_dir, write=not args.report,
                            blockers=Path(args.blockers).resolve() if args.blockers else None)
    except GenError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
