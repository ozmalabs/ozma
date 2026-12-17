# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""mDNS TXT parsing for seat identity and the VM guest-IP alias.

Covers the controller side of the Phase 4 registration-parity fix: Rust nodes
emit ``seat_id`` and both ``vm_ip``/``vm_guest_ip``, while Python soft nodes emit
only ``vm_ip``. No live zeroconf browser is involved.
"""

from __future__ import annotations

import pytest

from config import Config
from discovery import (
    DiscoveryService,
    _mesh_quic_fingerprint_from_txt,
    _mesh_quic_port_from_txt,
    _mesh_transports_from_txt,
    _protocol_from_txt,
    _seat_id_from_txt,
    _vm_guest_ip_from_txt,
)
from discovery_engine import UniversalDiscovery
from state import AppState

pytestmark = pytest.mark.unit


class _FakeServiceInfo:
    def __init__(self, service_type: str, name: str, properties: dict[str, str]):
        self.type = service_type
        self.name = name
        self.port = 7331
        self.properties = {
            key.encode(): value.encode() for key, value in properties.items()
        }

    async def async_request(self, _zeroconf, timeout: int = 3000) -> None:
        del timeout

    def parsed_addresses(self) -> list[str]:
        return ["10.0.0.50"]


async def _resolve(monkeypatch, name: str, properties: dict[str, str]):
    monkeypatch.setattr(
        "discovery.AsyncServiceInfo",
        lambda service_type, service_name: _FakeServiceInfo(
            service_type, service_name, properties
        ),
    )
    state = AppState()
    service = DiscoveryService(Config(), state)
    await service._resolve_and_add(None, "_ozma._udp.local.", name)
    return state.nodes[name]


class TestTxtFieldHelpers:
    def test_seat_id_is_trimmed_and_absent_for_old_nodes(self):
        assert _seat_id_from_txt({"seat_id": " rig-1-seat-0 "}) == "rig-1-seat-0"
        assert _seat_id_from_txt({}) == ""

    def test_protocol_pair_is_preferred_over_the_legacy_integer(self):
        assert _protocol_from_txt({"proto_major": "1", "proto_minor": "3"}) == (1, 0)
        assert _protocol_from_txt({"proto_major": "1", "proto_minor": "0"}) == (1, 0)

    def test_legacy_integer_is_treated_as_major_zero_minor(self):
        assert _protocol_from_txt({"proto": "1"}) == (1, 0)
        assert _protocol_from_txt({"proto_major": "1"}) == (1, 0)

    def test_a_different_major_is_not_negotiable(self):
        assert _protocol_from_txt({"proto_major": "2", "proto_minor": "0"}) is None
        assert _protocol_from_txt({"proto": "2"}) is None
        assert _protocol_from_txt({}) is None
        assert _protocol_from_txt({"proto": "not-a-number"}) is None

    def test_mesh_transports_prefers_the_advertised_list_and_defaults_legacy(self):
        assert _mesh_transports_from_txt({"mesh_transports": "wg,quic"}) == [
            "wg",
            "quic",
        ]
        assert _mesh_transports_from_txt({"mesh_transports": "QUIC, wg,quic"}) == [
            "quic",
            "wg",
        ]
        assert _mesh_transports_from_txt({"mesh.transports": "quic"}) == ["quic"]
        assert _mesh_transports_from_txt({}) == ["wg"]
        assert _mesh_transports_from_txt({"mesh_transports": ""}) == ["wg"]

    def test_mesh_quic_endpoint_defaults_legacy_and_parses_the_pin(self):
        assert _mesh_quic_port_from_txt({}) is None
        assert _mesh_quic_port_from_txt({"mesh_quic_port": "51821"}) == 51821
        assert _mesh_quic_port_from_txt({"mesh_quic_port": "0"}) is None
        assert _mesh_quic_port_from_txt({"mesh_quic_port": "not-a-port"}) is None
        fingerprint = "AB" * 32
        assert (
            _mesh_quic_fingerprint_from_txt({"mesh_quic_fingerprint": fingerprint})
            == fingerprint.lower()
        )
        assert _mesh_quic_fingerprint_from_txt({}) is None
        assert (
            _mesh_quic_fingerprint_from_txt({"mesh_quic_fingerprint": "deadbeef"})
            is None
        )

    def test_vm_ip_prefers_the_python_mdns_key_then_the_direct_alias(self):
        assert _vm_guest_ip_from_txt({"vm_ip": "10.0.0.42"}) == "10.0.0.42"
        assert _vm_guest_ip_from_txt({"vm_guest_ip": "10.0.0.43"}) == "10.0.0.43"
        assert (
            _vm_guest_ip_from_txt(
                {"vm_ip": "10.0.0.42", "vm_guest_ip": "10.0.0.43"}
            )
            == "10.0.0.42"
        )
        assert _vm_guest_ip_from_txt({}) is None


class TestDiscoveryRegistration:
    async def test_rust_node_registers_explicit_seat_and_guest_ip(self, monkeypatch):
        node = await _resolve(
            monkeypatch,
            "rig-1-seat-0._ozma._udp.local.",
            {
                "proto": "1",
                "role": "compute",
                "hw": "desktop-linux",
                "cap": "softnode,screen",
                "seat_id": "rig-1-seat-0",
                "vm_ip": "10.0.0.42",
                "vm_guest_ip": "10.0.0.42",
            },
        )

        assert node.seat_id == "rig-1-seat-0"
        assert node.vm_guest_ip == "10.0.0.42"
        assert node.host == "10.0.0.50"

    async def test_mesh_transports_are_stored_and_legacy_defaults_to_wg(self, monkeypatch):
        node = await _resolve(
            monkeypatch,
            "mesh-node._ozma._udp.local.",
            {
                "proto": "1",
                "role": "compute",
                "hw": "soft",
                "mesh_transports": "wg,quic",
            },
        )
        assert node.mesh_transports == ["wg", "quic"]
        assert node.to_dict()["mesh_transports"] == ["wg", "quic"]

        legacy = await _resolve(
            monkeypatch,
            "legacy-node._ozma._udp.local.",
            {"proto": "1", "role": "compute", "hw": "soft"},
        )
        assert legacy.mesh_transports == ["wg"]
        assert legacy.to_dict()["mesh_transports"] == ["wg"]

    async def test_mesh_quic_endpoint_is_stored_and_legacy_defaults_to_none(self, monkeypatch):
        fingerprint = "ab" * 32
        node = await _resolve(
            monkeypatch,
            "quic-node._ozma._udp.local.",
            {
                "proto": "1",
                "role": "compute",
                "hw": "soft",
                "mesh_transports": "wg,quic",
                "mesh_quic_port": "51821",
                "mesh_quic_fingerprint": fingerprint,
            },
        )
        assert node.mesh_quic_port == 51821
        assert node.mesh_quic_fingerprint == fingerprint
        assert node.to_dict()["mesh_quic_port"] == 51821
        assert node.to_dict()["mesh_quic_fingerprint"] == fingerprint

        legacy = await _resolve(
            monkeypatch,
            "legacy-quic._ozma._udp.local.",
            {"proto": "1", "role": "compute", "hw": "soft"},
        )
        assert legacy.mesh_quic_port is None
        assert legacy.mesh_quic_fingerprint is None
        assert "mesh_quic_fingerprint" not in legacy.to_dict()

    async def test_python_soft_node_still_parses_vm_ip_without_seat_id(self, monkeypatch):
        node = await _resolve(
            monkeypatch,
            "vm1._ozma._udp.local.",
            {
                "proto": "1",
                "role": "compute",
                "hw": "soft",
                "cap": "qmp,power",
                "vm_ip": "10.0.0.43",
            },
        )

        assert node.seat_id == ""
        assert node.vm_guest_ip == "10.0.0.43"

    async def test_non_compute_or_wrong_proto_is_ignored(self, monkeypatch):
        monkeypatch.setattr(
            "discovery.AsyncServiceInfo",
            lambda service_type, service_name: _FakeServiceInfo(
                service_type, service_name, {"proto": "2", "vm_ip": "10.0.0.44"}
            ),
        )
        state = AppState()
        service = DiscoveryService(Config(), state)
        await service._resolve_and_add(None, "_ozma._udp.local.", "bad._ozma._udp.local.")

        assert state.nodes == {}

    @pytest.mark.parametrize("camera_streams", [
        "not-json", "{}", "[null]", "[1]", '[{"name": false}]',
    ])
    async def test_malformed_camera_stream_txt_is_discarded(self, monkeypatch, camera_streams):
        node = await _resolve(
            monkeypatch,
            "camera-node._ozma._udp.local.",
            {"proto": "1", "machine_class": "camera", "camera_streams": camera_streams},
        )
        assert node.camera_streams == []

    async def test_valid_camera_stream_txt_is_preserved(self, monkeypatch):
        expected = [{"name": "main", "rtsp_inbound": "rtsp://camera/stream"}]
        import json

        node = await _resolve(
            monkeypatch,
            "camera-node._ozma._udp.local.",
            {"proto": "1", "machine_class": "camera", "camera_streams": json.dumps(expected)},
        )
        assert node.camera_streams == expected

    @pytest.mark.parametrize("camera_streams", ["{}", "[null]", '[{"hls": false}]'])
    async def test_universal_discovery_discards_malformed_camera_streams(self, camera_streams):
        state = AppState()
        discovery = UniversalDiscovery(Config(), state)
        info = type("Info", (), {"name": "camera._ozma._udp.local."})()
        await discovery._handle_ozma_node(
            info, "10.0.0.50", 7331,
            {"proto": "1", "machine_class": "camera", "camera_streams": camera_streams},
            "10.0.0.50:7331",
        )
        assert state.nodes[info.name].camera_streams == []

    async def test_protocol_pair_is_stored_and_survives_to_dict(self, monkeypatch):
        node = await _resolve(
            monkeypatch,
            "proto-node._ozma._udp.local.",
            {
                "proto": "1",
                "proto_major": "1",
                "proto_minor": "7",
                "role": "compute",
                "hw": "soft",
            },
        )

        # The controller implements minor 0, so a newer node negotiates down.
        assert (node.proto_major, node.proto_minor) == (1, 0)
        assert node.proto_version == 1
        serialized = node.to_dict()
        assert serialized["proto_major"] == 1
        assert serialized["proto_minor"] == 0
        assert serialized["proto_version"] == 1

    async def test_legacy_proto_only_node_negotiates_major_zero_minor(self, monkeypatch):
        node = await _resolve(
            monkeypatch,
            "legacy-node._ozma._udp.local.",
            {"proto": "1", "role": "compute", "hw": "soft"},
        )

        assert (node.proto_major, node.proto_minor) == (1, 0)

    async def test_a_pair_with_a_different_major_is_ignored(self, monkeypatch):
        monkeypatch.setattr(
            "discovery.AsyncServiceInfo",
            lambda service_type, service_name: _FakeServiceInfo(
                service_type,
                service_name,
                {"proto": "1", "proto_major": "2", "proto_minor": "0"},
            ),
        )
        state = AppState()
        service = DiscoveryService(Config(), state)
        await service._resolve_and_add(None, "_ozma._udp.local.", "future._ozma._udp.local.")

        assert state.nodes == {}
