#!/usr/bin/env python3
"""Regression check: the legacy capability never copies node tokens into NodeInfo.

The capability SDK is stubbed because this exercises only CoreRegistryShim's
snapshot projection; the actual Python controller NodeInfo model is imported.
"""

from __future__ import annotations

import importlib.util
import os
import sys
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
        node_tokens=SimpleNamespace(get=lambda _node_id: "stored-token"),
    )
    shim = worker.CoreRegistryShim()
    shim.app_state = app_state
    shim._apply(
        {
            "nodes": [
                {"id": "node-1", "host": "127.0.0.1", "port": 7380},
            ],
            "active_node_id": None,
        }
    )

    node = app_state.nodes["node-1"]
    assert node.api_token == "", "the registry shim copied a node token into NodeInfo"
    assert app_state.core_node_http == shim.node_http
    assert app_state.core_node_gateway_request == shim.node_gateway_request
    print("PASS: NodeInfo token scrubbed; core node adapters installed")


if __name__ == "__main__":
    main()
