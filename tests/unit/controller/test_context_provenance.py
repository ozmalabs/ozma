# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Request-time scope and provenance of controller intent evidence."""

from unittest.mock import Mock

import pytest

from controller.auth import AuthContext
from controller.focus_history import FocusHistory
from controller.intent_context import intent_context
from controller.state import AppState, NodeInfo


@pytest.fixture
def state(tmp_path):
    state = AppState(node_token_store_path=tmp_path / "tokens.json")
    state.focus_history = FocusHistory()
    for name in ("desk", "laptop", "tablet", "studio", "office"):
        node = NodeInfo(name, "127.0.0.1", 7331, "compute", "pc", "1", 1, owner_id="alice")
        node.share_permissions["bob"] = "use"
        state.nodes[name] = node
    return state


def activate(state, user, *nodes):
    for node in nodes:
        state.focus_history.record(state.active_node_id, node, user_id=user)
        state.active_node_id = node


def context(state, user, *, scope="read", router=None):
    ctx = AuthContext(True, [scope], "127.0.0.1", "jwt", user_id=user)
    return intent_context(state, ctx, origin=None, stream_router=router)


def transitions(result):
    return [(event["from_node_id"], event["to_node_id"]) for event in result["focus_history"]]


def test_shared_nodes_do_not_transfer_focus_history_between_users(state):
    activate(state, "alice", "desk", "laptop")
    assert transitions(context(state, "alice")) == [("desk", "laptop")]
    assert context(state, "bob")["focus_history"] == []

    activate(state, "bob", "tablet")
    for user in ("alice", "bob"):
        result = context(state, user)
        assert result["active_device_id"] == "tablet"
        assert result["focus_history"] == []

    activate(state, "bob", "studio")
    assert transitions(context(state, "bob")) == [("tablet", "studio")]
    activate(state, "alice", "laptop")
    assert context(state, "alice")["focus_history"] == []


def test_revoked_intermediate_endpoint_cuts_off_older_visible_history(state):
    activate(state, "bob", "desk", "laptop", "tablet", "studio", "office")
    before = context(state, "bob")["focus_history"]
    assert len(before) == 4
    del state.nodes["tablet"].share_permissions["bob"]

    result = context(state, "bob")
    assert result["active_device_id"] == "office"
    assert transitions(result) == [("studio", "office")]
    assert result["focus_history"] == before[:1]
    assert before[0]["evidence"] == "controller.active_node_changed"


def test_hidden_active_endpoint_suppresses_focus_even_for_router_admin(state):
    activate(state, "bob", "desk", "laptop", "tablet")
    del state.nodes["tablet"].share_permissions["bob"]
    result = context(state, "bob", scope="admin")
    assert result["active_device_id"] is None
    assert result["focus_history"] == []


def test_visible_active_node_must_match_latest_history_anchor(state):
    activate(state, "alice", "desk", "laptop", "tablet")
    state.active_node_id = "laptop"
    result = context(state, "alice")
    assert result["active_device_id"] == "laptop"
    assert result["focus_history"] == []


def test_inventory_matches_in_route_labels_supply_only_global_counts(state):
    router = Mock()
    router.list_routes.return_value = [{
        "id": "desk", "name": "office", "active": True,
        "input": {"id": "laptop", "name": "studio"}, "outputs": [{"id": "tablet"}],
    }]
    assert context(state, "alice", router=router)["routes"]["evidence"] == "unavailable"
    router.list_routes.assert_not_called()

    assert context(state, "alice", scope="admin", router=router) == {
        "user_id": "alice", "origin_device_id": None, "location": None,
        "active_device_id": None, "focus_history": [],
        "routes": {
            "evidence": "stream_router.active", "active_route_count": 1,
            "active_output_count": 1, "device_bindings": [],
        },
    }
