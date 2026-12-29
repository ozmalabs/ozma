# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Physical location is optional and specific to each graph device."""

import sys
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "controller"))

from routing.builder import GraphBuilder
from routing.graph import RoutingGraph
from routing.model import InfoQuality, PhysicalLocation


def _graph():
    node = SimpleNamespace(id="kitchen-display", host="192.0.2.10", port=7331)
    graph = RoutingGraph()
    GraphBuilder(graph).rebuild(SimpleNamespace(nodes={node.id: node}))
    return graph


def test_builder_does_not_infer_physical_location():
    devices = _graph().to_dict()["devices"]
    assert len(devices) == 3
    for device in devices:
        assert "physical" not in device["location"]


def test_graph_projects_only_explicit_physical_location_on_its_device():
    graph = _graph()
    node = graph.get_device("node:kitchen-display")
    assert node is not None
    node.location.physical = PhysicalLocation(
        site="Main", space="Studio", placement="Desk", quality=InfoQuality.user,
    )

    devices = {d["id"]: d for d in graph.to_dict()["devices"]}
    assert devices[node.id]["location"] == {
        "machine_id": "kitchen-display",
        "overlay_ip": "192.0.2.10",
        "bus": "network",
        "physical": {
            "site": "Main", "space": "Studio", "placement": "Desk",
            "quality": "user", "mobile": False,
        },
    }
    assert "physical" not in devices["target:kitchen-display"]["location"]
    assert "physical" not in devices["controller"]["location"]
