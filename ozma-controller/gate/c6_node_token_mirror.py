#!/usr/bin/env python3
"""Regression checks: the capability never loads or forwards node API tokens.

The capability SDK is stubbed because this exercises only CoreRegistryShim's
snapshot projection; the actual Python controller NodeInfo model is imported.
"""

from __future__ import annotations

import importlib.util
import json
import os
import sys
import tempfile
import types
from pathlib import Path
from types import SimpleNamespace


ROOT = Path(__file__).resolve().parents[2]
os.environ.setdefault("OZMA_CAPABILITY_SOCKET", "/tmp/c6-node-token-mirror-test")
os.environ.setdefault("OZMA_CAPABILITY_LAUNCH_HANDLE", "test-handle")
sys.path.insert(0, str(ROOT / "controller"))

# Import the worker module without installing a worker connection. The shim
# definition needs only these SDK symbols at module load time.
capability = types.ModuleType("ozma_capability")
capability.__path__ = []
capability.Capability = type("Capability", (), {})
capability.read_launch_environment = lambda: (
    os.environ["OZMA_CAPABILITY_SOCKET"],
    os.environ["OZMA_CAPABILITY_LAUNCH_HANDLE"],
)
capability.wire = SimpleNamespace(read_frame=None)
asgi = types.ModuleType("ozma_capability.asgi")
asgi.AsgiAdapter = type("AsgiAdapter", (), {})
sys.modules["ozma_capability"] = capability
sys.modules["ozma_capability.asgi"] = asgi

worker_path = ROOT / "ozma-controller/legacy/ozma_legacy_capability.py"
spec = importlib.util.spec_from_file_location("ozma_legacy_capability", worker_path)
if spec is None or spec.loader is None:
    raise RuntimeError(f"could not load {worker_path}")
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)

import state  # noqa: E402  (controller path is added above)


def main() -> None:
    existing = state.NodeInfo(
        id="node-1",
        host="127.0.0.1",
        port=7380,
        role="node",
        hw="",
        fw_version="",
        proto_version="",
        api_token="stale-in-memory-token",
    )
    app_state = SimpleNamespace(
        nodes={"node-1": existing},
        active_node_id=None,
        node_api_token="stale-controller-fallback",
        node_tokens=SimpleNamespace(get=lambda _node_id: "stored-token"),
    )
    shim = worker.CoreRegistryShim()
    shim.app_state = app_state
    shim._apply(
        {
            "nodes": [
                {
                    "id": "node-1",
                    "host": "10.0.0.1",
                    "registered_host": "127.0.0.1",
                    "port": 7380,
                },
            ],
            "active_node_id": None,
        }
    )

    node = app_state.nodes["node-1"]
    assert node.api_token == "", "the registry shim copied a node token into NodeInfo"
    assert app_state.core_node_http == shim.node_http
    assert app_state.core_node_gateway_request == shim.node_gateway_request
    assert app_state.node_api_token == "", "the capability retained the controller node-token fallback"

    # The capability worker's NodeTokenStore facade must not read, return, or
    # rewrite the core-owned compatibility file.
    from node_tokens import NodeTokenStore

    shim._disable_node_tokens(NodeTokenStore)
    with tempfile.TemporaryDirectory(prefix="c6-node-token-") as directory:
        token_file = Path(directory) / "node_tokens.json"
        original = json.dumps({"nodes": {"node-1": {"token": "stored-token"}}})
        token_file.write_text(original)
        store = NodeTokenStore(token_file)
        assert store.get("node-1") == ""
        assert store.find_by_token("stored-token") == ""
        assert store.set("node-1", "new-token") is False
        assert token_file.read_text() == original

    identity = worker.CoreIdentityShim()
    node_scope = {
        "type": "http",
        "path": "/api/v1/turn/credentials",
        "headers": [(b"authorization", b"Bearer node-api-secret")],
    }
    identity.apply(node_scope, worker.CoreIdentity("node", "node-1", ("read",), None, None))
    assert all(name != b"authorization" for name, _ in node_scope["headers"])

    # A route-declared component credential is independent of the node API
    # token and still reaches its capability handler.
    component_scope = {
        "type": "http",
        "path": "/api/v1/node-components/nodes/node-1/catalog",
        "headers": [(b"authorization", b"Bearer component-update-secret")],
    }
    identity.apply(component_scope, worker.CoreIdentity("none", "", (), None, None))
    assert (b"authorization", b"Bearer component-update-secret") in component_scope["headers"]
    print("PASS: node token store empty; node bearer stripped; component credential preserved")


if __name__ == "__main__":
    main()
