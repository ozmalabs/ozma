"""Unit tests for AppState and NodeInfo."""

import pytest

from state import NodeInfo

pytestmark = pytest.mark.unit


class TestNodeInfo:
    def test_construction(self, make_node):
        node = make_node(id="test._ozma._udp.local.")
        assert node.id == "test._ozma._udp.local."
        assert node.host == "10.0.0.5"
        assert node.port == 7331

    def test_default_capabilities(self, make_node):
        node = make_node()
        assert "hid" in node.capabilities

    def test_custom_fields(self, make_node):
        node = make_node(hw="rpi4", vnc_host="192.168.1.5", vnc_port=5901)
        assert node.hw == "rpi4"
        assert node.vnc_host == "192.168.1.5"
        assert node.vnc_port == 5901

    def test_mesh_transports_default_and_round_trip(self, make_node):
        legacy = make_node()
        assert legacy.mesh_transports == ["wg"]
        assert legacy.to_dict()["mesh_transports"] == ["wg"]

        node = make_node(mesh_transports=["wg", "quic"])
        serialized = node.to_dict()
        assert serialized["mesh_transports"] == ["wg", "quic"]
        assert NodeInfo(**{
            key: value
            for key, value in serialized.items()
            if key in NodeInfo.__dataclass_fields__
        }).mesh_transports == ["wg", "quic"]

    def test_mesh_quic_endpoint_defaults_and_round_trips(self, make_node):
        legacy = make_node()
        assert legacy.mesh_quic_port is None
        assert legacy.mesh_quic_fingerprint is None
        assert "mesh_quic_port" not in legacy.to_dict()
        assert "mesh_quic_fingerprint" not in legacy.to_dict()

        fingerprint = "ef" * 32
        node = make_node(mesh_quic_port=51821, mesh_quic_fingerprint=fingerprint)
        serialized = node.to_dict()
        assert serialized["mesh_quic_port"] == 51821
        assert serialized["mesh_quic_fingerprint"] == fingerprint
        restored = NodeInfo(**{
            key: value
            for key, value in serialized.items()
            if key in NodeInfo.__dataclass_fields__
        })
        assert restored.mesh_quic_port == 51821
        assert restored.mesh_quic_fingerprint == fingerprint


class TestAppState:
    def test_empty_state(self, app_state):
        assert len(app_state.nodes) == 0
        assert app_state.active_node_id is None

    def test_add_node(self, app_state, make_node):
        node = make_node(id="n1._ozma._udp.local.")
        app_state.nodes[node.id] = node
        assert "n1._ozma._udp.local." in app_state.nodes

    def test_remove_node(self, app_state, make_node):
        node = make_node(id="n1._ozma._udp.local.")
        app_state.nodes[node.id] = node
        del app_state.nodes[node.id]
        assert "n1._ozma._udp.local." not in app_state.nodes

    def test_populated_state(self, populated_state):
        assert len(populated_state.nodes) == 2
        assert "hw-1._ozma._udp.local." in populated_state.nodes
        assert "sw-1._ozma._udp.local." in populated_state.nodes

    def test_set_active(self, populated_state):
        populated_state.active_node_id = "hw-1._ozma._udp.local."
        assert populated_state.active_node_id == "hw-1._ozma._udp.local."

    def test_get_active_node(self, populated_state):
        populated_state.active_node_id = "hw-1._ozma._udp.local."
        if hasattr(populated_state, 'get_active_node'):
            node = populated_state.get_active_node()
            assert node is not None
            assert node.id == "hw-1._ozma._udp.local."
