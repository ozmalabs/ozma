# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Direct registration protocol negotiation.

Rust nodes send ``{"protocol": {"major": n, "minor": n}}`` beside the legacy
integer ``proto``. Older payloads remain valid and are treated as ``1.0``.
"""

from __future__ import annotations

from pathlib import Path

import pytest

from state import AppState

pytestmark = pytest.mark.unit


def _client(state: AppState, tmp_path: Path):
    from fastapi.testclient import TestClient
    from api import build_app
    from scenarios import ScenarioManager

    app = build_app(state, ScenarioManager(tmp_path / "scenarios.json", state))
    return TestClient(app)


def _payload(**overrides) -> dict:
    payload = {
        "id": "node-a._ozma._udp.local.",
        "host": "10.0.0.10",
        "port": 7331,
    }
    payload.update(overrides)
    return payload


def test_protocol_pair_is_negotiated_and_stored(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register",
        json=_payload(protocol={"major": 1, "minor": 5}),
    )

    assert response.status_code == 200
    node = state.nodes["node-a._ozma._udp.local."]
    # The controller implements minor 0, so a newer node negotiates down.
    assert (node.proto_major, node.proto_minor) == (1, 0)
    assert node.proto_version == 1
    body = response.json()["node"]
    assert body["proto_major"] == 1
    assert body["proto_minor"] == 0
    assert body["proto_version"] == 1


def test_a_missing_pair_is_a_legacy_node_at_one_zero(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register", json=_payload()
    )

    assert response.status_code == 200
    node = state.nodes["node-a._ozma._udp.local."]
    assert (node.proto_major, node.proto_minor) == (1, 0)
    assert node.proto_version == 1


def test_the_legacy_integer_proto_still_registers(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register", json=_payload(proto="1")
    )

    assert response.status_code == 200
    assert state.nodes["node-a._ozma._udp.local."].proto_minor == 0


def test_mesh_transports_are_stored_from_direct_registration(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register",
        json=_payload(mesh_transports=["wg", "quic"]),
    )

    assert response.status_code == 200
    node = state.nodes["node-a._ozma._udp.local."]
    assert node.mesh_transports == ["wg", "quic"]
    assert response.json()["node"]["mesh_transports"] == ["wg", "quic"]


def test_legacy_registration_defaults_to_wireguard_only(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register", json=_payload()
    )

    assert response.status_code == 200
    node = state.nodes["node-a._ozma._udp.local."]
    assert node.mesh_transports == ["wg"]
    assert node.to_dict()["mesh_transports"] == ["wg"]
    assert node.mesh_quic_port is None
    assert node.mesh_quic_fingerprint is None


def test_mesh_quic_endpoint_is_stored_from_direct_registration(tmp_path):
    fingerprint = "cd" * 32
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register",
        json=_payload(
            mesh_transports=["wg", "quic"],
            mesh_quic_port="51821",
            mesh_quic_fingerprint=fingerprint.upper(),
        ),
    )

    assert response.status_code == 200
    node = state.nodes["node-a._ozma._udp.local."]
    assert node.mesh_quic_port == 51821
    assert node.mesh_quic_fingerprint == fingerprint
    body = response.json()["node"]
    assert body["mesh_quic_port"] == 51821
    assert body["mesh_quic_fingerprint"] == fingerprint


def test_malformed_mesh_quic_fields_are_ignored_not_trusted(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register",
        json=_payload(mesh_quic_port="0", mesh_quic_fingerprint="deadbeef"),
    )

    assert response.status_code == 200
    node = state.nodes["node-a._ozma._udp.local."]
    assert node.mesh_quic_port is None
    assert node.mesh_quic_fingerprint is None


def test_a_different_major_is_a_typed_unsupported_protocol_error(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register",
        json=_payload(protocol={"major": 2, "minor": 0}),
    )

    assert response.status_code == 400
    assert response.json()["detail"]["code"] == "unsupported_protocol"
    assert state.nodes == {}


def test_the_legacy_integer_major_is_validated_too(tmp_path):
    state = AppState()
    response = _client(state, tmp_path).post(
        "/api/v1/nodes/register", json=_payload(proto="2")
    )

    assert response.status_code == 400
    assert response.json()["detail"]["code"] == "unsupported_protocol"
    assert state.nodes == {}
