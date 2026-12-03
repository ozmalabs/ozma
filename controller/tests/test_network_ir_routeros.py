import json
from pathlib import Path

import pytest

from controller.network_ir.model import OperationStatus
from controller.network_ir.routeros import RouterOSProvider

FIXTURES = Path(__file__).parents[1] / "network_ir" / "fixtures" / "routeros-cases.json"
NOW = "2026-01-01T00:00:00Z"


def cases():
    return {item["id"]: item for item in json.loads(FIXTURES.read_text())["cases"]}


@pytest.mark.parametrize("case_id", ["success", "empty", "partial", "unavailable", "unknown-data"])
def test_import_fixture_evidence_and_raw_preservation(case_id):
    case = cases()[case_id]
    snapshot = RouterOSProvider().import_snapshot(case["raw"], scope="router:fixture")
    assert snapshot["evidence"]["status"] == case["expected_status"]
    assert snapshot["scope"] == "router:fixture"
    if case_id == "success":
        interface = snapshot["interfaces"][0]
        assert interface["offload"] == {"configured": True, "operational": False}
        assert interface["routeros"]["vendor-extra"] == "kept"
    if case_id == "unknown-data":
        assert snapshot["provider_observations"]["bridges"][0]["vendor-unknown"] == {"x": 1}
        assert snapshot["interfaces"][0]["routeros"]["future-field"] == "opaque"


def test_vlan_policy_lowering_is_offline_and_unknown_ops_are_unsupported():
    snapshot = RouterOSProvider().import_snapshot(cases()["success"]["raw"], scope="router:fixture")
    assert snapshot["policy"]["rules"] == [{
        "order": 0, "action": "allow", "selector": {"vlan": "20"},
        "routeros": cases()["success"]["raw"]["bridge_vlans"][0],
    }]
    exact = RouterOSProvider().evaluate(snapshot, operation="inventory", now=NOW)
    unsupported = RouterOSProvider().evaluate(snapshot, operation="configure-vlan", now=NOW)
    assert exact.status is OperationStatus.EXACT
    assert unsupported.status is OperationStatus.UNSUPPORTED
    assert unsupported.residuals


@pytest.mark.asyncio
async def test_read_none_and_exception_are_recorded_not_empty_success():
    class Client:
        async def _call(self, method, path):
            if path.endswith("/vlan"):
                raise OSError("fixture failure")
            if path.endswith("/port"):
                return None
            return []

    raw = await RouterOSProvider(Client()).read_raw()
    assert raw["_read_errors"] == {"bridge_ports": "unavailable", "bridge_vlans": "OSError"}
    snapshot = RouterOSProvider().import_snapshot(raw, scope="router:test")
    assert snapshot["evidence"]["status"] == "partial"
    assert snapshot["provider_observations"]["read_errors"]
