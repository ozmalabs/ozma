#!/usr/bin/env python3
"""Regression checks: the capability never loads or forwards node API tokens.

The capability SDK is stubbed because this exercises only CoreRegistryShim's
snapshot projection; the actual Python controller NodeInfo model is imported.
"""

from __future__ import annotations

import asyncio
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
    assert (b'authorization', b'Bearer component-update-secret') in component_scope['headers']

    # Core node/focus events dispatch directly to GraphQL and remain on the
    # legacy queue for its WebSocket, notifications and control consumers.
    app_state.events = asyncio.Queue()
    delivered = []

    async def dispatch(event):
        if event["type"] in {
            "org.ozma.controller.core.node.registered",
            "org.ozma.controller.core.node.updated",
            "org.ozma.controller.core.node.removed",
            "org.ozma.controller.core.focus.changed",
            "user.created",
            "user.deleted",
        }:
            delivered.append(event)
            return True
        return False

    app_state.core_event_dispatch = dispatch
    shim = worker.CoreRegistryShim()
    shim.app_state = app_state

    async def check_core_event():
        await shim.on_core_event(SimpleNamespace(
            topic="org.ozma.controller.core.focus.changed",
            data={"previous_node_id": "node-a", "active_node_id": "node-b", "scenario_id": None},
        ))

    asyncio.run(check_core_event())
    expected = {
        "type": "org.ozma.controller.core.focus.changed",
        "previous_node_id": "node-a",
        "active_node_id": "node-b",
        "scenario_id": None,
    }
    assert delivered == [expected]
    queued_focus = app_state.events.get_nowait()
    assert queued_focus == expected
    assert queued_focus.core_graphql_dispatched is True
    assert app_state.events.empty()

    # Non-GraphQL core events still reach the legacy event consumers without
    # dispatching to the GraphQL registry or refreshing the node snapshot.
    delivered.clear()
    original_ensure_future = asyncio.ensure_future
    try:
        asyncio.ensure_future = lambda *_args, **_kwargs: (_ for _ in ()).throw(
            AssertionError("non-node lifecycle event triggered a registry refresh")
        )
        asyncio.run(shim.on_core_event(SimpleNamespace(
            topic="org.ozma.controller.core.capability.state_changed",
            data={"capability": "network-services", "generation": 4, "state": "serving"},
        )))
    finally:
        asyncio.ensure_future = original_ensure_future
    assert delivered == []
    assert app_state.events.get_nowait() == {
        "type": "org.ozma.controller.core.capability.state_changed",
        "capability": "network-services",
        "generation": 4,
        "state": "serving",
    }
    assert app_state.events.empty()

    # Core user events also dispatch directly to GraphQL while retaining the
    # historical payload on AppState.events for non-GraphQL consumers.
    core_identity = worker.CoreIdentityShim()
    core_identity.app_state = app_state
    delivered.clear()

    async def check_user_event():
        await core_identity.on_user_event(SimpleNamespace(
            topic="org.ozma.controller.core.user.created",
            data={"user": {"id": "user-1", "name": "Alice"}},
        ))

    asyncio.run(check_user_event())
    expected_user = {"type": "user.created", "user": {"id": "user-1", "name": "Alice"}}
    assert delivered == [expected_user]
    queued_user = app_state.events.get_nowait()
    assert queued_user == expected_user
    assert queued_user.core_graphql_dispatched is True
    assert app_state.events.empty()

    delivered.clear()
    async def check_deleted_user_event():
        await core_identity.on_user_event(SimpleNamespace(
            topic="org.ozma.controller.core.user.deleted",
            data={"user_id": "user-1"},
        ))

    asyncio.run(check_deleted_user_event())
    expected_deleted_user = {"type": "user.deleted", "user_id": "user-1"}
    assert delivered == [expected_deleted_user]
    queued_deleted_user = app_state.events.get_nowait()
    assert queued_deleted_user == expected_deleted_user
    assert queued_deleted_user.core_graphql_dispatched is True
    assert app_state.events.empty()

    # The legacy UserManager is a read-only view of the core-owned user file.
    from users import UserManager, Zone
    with tempfile.TemporaryDirectory(prefix="c6-core-users-") as directory:
        user_path = Path(directory) / "users.json"
        source = UserManager(user_path)
        core_user = source.create_user("core-owner", "Core Owner", password="pw")
        source.set_zone(Zone("zone-1", core_user.id, "Home", "home"))
        before = user_path.read_bytes()
        lock_path = Path(str(user_path) + ".lock")
        lock_before = lock_path.read_bytes()
        os.environ["OZMA_CORE_USERS_FILE"] = str(user_path)
        worker.CoreIdentityShim._fresh_user_manager(UserManager)
        mirror = UserManager(Path(directory) / "ignored-users.json")
        assert mirror.get_user(core_user.id).username == "core-owner"
        assert mirror.get_by_username("core-owner").id == core_user.id
        assert mirror.list_users()[0].id == core_user.id
        assert mirror.get_user(core_user.id).password_hash == ""
        assert mirror.get_by_username("core-owner").password_hash == ""
        assert mirror.list_users()[0].password_hash == ""
        assert mirror._users[core_user.id].password_hash == ""
        mirror.get_user(core_user.id).role = "guest"
        mirror.get_by_username("core-owner").display_name = "Locally changed"
        mirror.list_users()[0].password_hash = "attacker-controlled"
        assert mirror.get_user(core_user.id).role == "owner"
        assert mirror.get_by_username("core-owner").display_name == "Core Owner"
        assert mirror.list_users()[0].password_hash == ""
        mirror.zone.name = "Locally changed"
        assert mirror.zone.name == "Home"
        assert mirror.has_users()
        for mutate in (
            lambda: mirror.create_user("intruder", "Intruder"),
            lambda: mirror.create_user_with_hash("intruder", "Intruder", "hash"),
            lambda: mirror.update_user(core_user.id, display_name="Changed"),
            lambda: mirror.delete_user(core_user.id),
            lambda: mirror.authenticate("core-owner", "pw"),
            lambda: mirror.set_zone(Zone("z", core_user.id, "home", "")),
            lambda: mirror._save(),
        ):
            try:
                mutate()
            except PermissionError as error:
                assert str(error) == "users are owned by the Rust core"
            else:
                raise AssertionError("legacy UserManager mutated core-owned users")
        assert user_path.read_bytes() == before
        assert lock_path.read_bytes() == lock_before
        updated = json.loads(before)
        updated["users"][0]["display_name"] = "Updated by core"
        updated["users"][0]["password_hash"] = "core-updated-hash"
        user_path.write_text(json.dumps(updated))
        refreshed = mirror.get_user(core_user.id)
        assert refreshed.display_name == "Updated by core"
        assert refreshed.password_hash == ""
    os.environ.pop("OZMA_CORE_USERS_FILE", None)

    print("PASS: node token isolation, core lifecycle forwarding, and read-only user ownership")


if __name__ == "__main__":
    main()
