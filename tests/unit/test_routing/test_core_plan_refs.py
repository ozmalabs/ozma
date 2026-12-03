# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import json
from pathlib import Path

from controller.routing.core_plan_refs import directional_port_ref
from controller.routing.model import MediaType, Port, PortDirection


def test_shared_connector_fixture_matches_routing_ports():
    fixture = Path(__file__).resolve().parents[2] / "fixtures/core-plan/c1.json"
    expected = json.loads(fixture.read_text(encoding="utf-8"))["ports"]
    ports = [
        Port("media:source", "device:compound", PortDirection.source, MediaType.video),
        Port("media:sink", "device:compound", PortDirection.sink, MediaType.video),
    ]
    assert [
        directional_port_ref(port, scope="fixture:seat", connector_id="connector:1")
        for port in ports
    ] == expected
