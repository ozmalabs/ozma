"""Regression guard for core node list/detail stream proxy ownership.

The routes must stay core-owned and must not call the video-streams module;
the advertised proxy URL is derived by a pure predicate matching the Rust core.
No blanket resolution notes, splits or submodule exceptions may hide a call.
"""

from __future__ import annotations

import ast
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
TOOLS = REPO / "tools" / "controller_migration"
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import capability_map  # noqa: E402
import ownership_map  # noqa: E402

NODE_PATHS = ("/api/v1/nodes", "/api/v1/nodes/{node_id}")


def _handler(name: str) -> ast.AsyncFunctionDef:
    tree = ast.parse((REPO / "controller" / "api.py").read_text())
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"handler {name} not found")


def test_nodes_routes_are_core_owned_without_capability_resolution():
    for path in NODE_PATHS:
        owners = [
            owner for rx, owner, _why in ownership_map.PATH_OWNER_OVERRIDES
            if re.search(rx, path)
        ]
        assert owners and owners[0] == capability_map.CORE, path
        resolutions = [
            (rx, kinds) for rx, kinds, _note in ownership_map.RESOLUTION_NOTES
            if re.search(rx, path)
        ]
        assert resolutions == [], f"unexpected resolution note for {path}: {resolutions}"

    # No blanket exceptions for the video-streams module that owns stream.py.
    assert capability_map.capability_of("stream") == "video-streams"
    assert "stream" not in capability_map.SUBMODULE_EXCEPTIONS
    assert "stream" not in capability_map.SPLITS


def test_nodes_handlers_do_not_reach_stream_manager():
    for name in ("list_nodes", "get_node"):
        handler = _handler(name)
        names = {n.id for n in ast.walk(handler) if isinstance(n, ast.Name)}
        assert "streams" not in names, name
        called = {
            n.func.id for n in ast.walk(handler)
            if isinstance(n, ast.Call) and isinstance(n.func, ast.Name)
        }
        assert "_core_proxy_stream_url" in called, name

    helper = _handler("_core_proxy_stream_url")
    source = ast.unparse(helper)
    assert "streams" not in {n.id for n in ast.walk(helper) if isinstance(n, ast.Name)}
    assert "http://" not in source and "https://" not in source
    assert "quote(node_id" in source
