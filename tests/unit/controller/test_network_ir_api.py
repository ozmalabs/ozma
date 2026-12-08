import json
from datetime import datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace

import pytest
from fastapi.testclient import TestClient

pytestmark = pytest.mark.unit

ROOT = Path(__file__).parents[3]


def _build_app(tmp_path: Path, *, auth_enabled: bool = False, keypair=None):
    import sys
    sys.path.insert(0, str(ROOT / "controller"))
    from api import build_app
    from auth import AuthConfig
    from scenarios import ScenarioManager
    from state import AppState
    from stream import StreamManager

    state = AppState()
    app = build_app(
        state,
        ScenarioManager(tmp_path / "scenarios.json", state),
        streams=StreamManager(state, static_dir=tmp_path / "streams"),
        auth_config=AuthConfig(enabled=auth_enabled),
        mesh_ca=SimpleNamespace(controller_keypair=keypair) if keypair else None,
    )
    return app, state


def _token(keypair, scopes):
    from auth import create_jwt
    return create_jwt(keypair, scopes, subject="network-test")


def _fixture(name: str):
    return json.loads((ROOT / "controller/network_ir/fixtures" / name).read_text())


def test_read_only_inventory_api_redacts_raw_data_and_explains_unknown_flow(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(ROOT / "controller"))
    monkeypatch.setenv("OZMA_NETWORK_IR_FIXTURES", str(ROOT / "controller/network_ir/fixtures"))
    app, state = _build_app(tmp_path)
    client = TestClient(app)

    inventory = client.get("/api/v1/network/inventory")
    assert inventory.status_code == 200
    body = inventory.json()
    assert {item["scope"] for item in body["observations"]} == {
        "fixture:linux", "fixture:routeros", "fixture:n3:linux", "fixture:n3:routeros",
    }
    assert "vendor-extra" not in inventory.text
    assert "mikrotik-routeros" not in inventory.text
    router = next(item for item in body["observations"] if item["scope"] == "fixture:routeros")
    assert router["evidence"]["provider"] == "routeros"
    assert router["policy"]["default"] == "unknown"
    assert all(item["evidence"].get("synthetic_replay") is True
               for item in body["observations"] if item["scope"].startswith("fixture:n3:"))

    flow = client.get("/api/v1/network/inventory/fixture:routeros/explain?operation=display-flow")
    assert flow.status_code == 200
    assert flow.json()["status"] == "indeterminate"
    assert flow.json()["finding"]["coverage"] == "unknown"
    assert any("end-to-end flow evidence" in r["reason"] for r in flow.json()["residuals"])


@pytest.mark.parametrize("provider", ["linux", "routeros"])
def test_shared_flow_vector_through_controller(tmp_path, monkeypatch, provider):
    monkeypatch.setenv("OZMA_NETWORK_IR_FIXTURES", str(ROOT / "controller/network_ir/fixtures"))
    app, state = _build_app(tmp_path)
    client = TestClient(app)
    vector = _fixture("n3-flow-vector.json")
    scope = vector["providers"][provider]["scope"]
    endpoint = f"/api/v1/network/inventory/{scope}/explain"
    for operation, expected in vector["expected"].items():
        response = client.get(endpoint, params={"operation": operation})
        assert response.status_code == 200
        body = response.json()
        assert {"status": body["status"], **body["finding"]} == expected
        assert body["residuals"] == []

    snapshot = state.network_inventory.get(scope)
    stale_at = (datetime.fromisoformat(snapshot["evidence"]["observed_at"]) + timedelta(hours=1)).isoformat()
    stale = state.network_inventory.evaluate(scope, operation="display-flow", now=stale_at)
    assert stale.status.value == "indeterminate"
    assert stale.finding.coverage == "partial"

    state.network_inventory.record_refresh_failure(scope)
    response = client.get(endpoint, params={"operation": "display-flow"}).json()
    assert response["status"] == "indeterminate"
    assert response["finding"]["coverage"] == "partial"
    assert state.network_inventory.get(scope) == snapshot

    state.network_inventory.publish_batch({scope: snapshot})
    response = client.get(endpoint, params={"operation": "display-flow"}).json()
    assert response["finding"]["coverage"] == "unknown"


@pytest.mark.parametrize("gap", ["missing-attachment", "missing-path", "critical-extension", "partial-inventory", "rule-overlap", "unknown-rule"])
def test_fixture_flow_does_not_infer_verdict_across_evidence_gaps(gap):
    from controller.network_ir.flow_fixture import evaluate_fixture_flow
    from controller.network_ir.linux import import_rtnetlink

    vector = _fixture("n3-flow-vector.json")
    provider = vector["providers"]["linux"]
    vector.update(scope=provider["scope"], attachments=provider["attachments"])
    now = "2026-01-01T00:00:00Z"
    snapshot = import_rtnetlink(provider["raw"], scope=provider["scope"], observed_at=now)
    if gap == "missing-attachment":
        snapshot["interfaces"].pop()
    elif gap == "missing-path":
        del vector["paths"]["management-isolation"]
    elif gap == "critical-extension":
        snapshot["extensions"] = [{"namespace": "test", "name": "unknown", "critical": True}]
    elif gap == "partial-inventory":
        snapshot["evidence"]["status"] = "partial"
    else:
        selector = dict(vector["selectors"]["management-isolation"], transport="tcp", destination_port=443)
        if gap == "unknown-rule":
            selector["connection_state"] = "established"
        vector["policy"]["rules"].insert(0, {"selector": selector, "verdict": "permitted"})
    result = evaluate_fixture_flow(snapshot, vector, operation="management-isolation", now=now, refresh_failed=False)
    assert result.status.value == "indeterminate"
    assert result.finding.verdict == "indeterminate"
    assert result.finding.coverage == "partial"
    assert result.residuals


def test_inventory_and_explain_require_read_scope_when_auth_enabled(tmp_path):
    from transport import IdentityKeyPair
    keypair = IdentityKeyPair.generate()
    app, _ = _build_app(tmp_path, auth_enabled=True, keypair=keypair)
    client = TestClient(app)
    read_token = _token(keypair, ["read"])
    write_token = _token(keypair, ["write"])
    for url in (
        "/api/v1/network/inventory",
        "/api/v1/network/inventory/missing:scope/explain?operation=inventory",
    ):
        assert client.get(url).status_code == 401
        assert client.get(url, headers={"Authorization": f"Bearer {read_token}"}).status_code == 200
        assert client.get(url, headers={"Authorization": f"Bearer {write_token}"}).status_code == 403


def test_stale_or_critical_evidence_is_indeterminate_and_failed_refresh_keeps_good(tmp_path, monkeypatch):
    from controller.network_ir.model import analyze
    from controller.network_ir.integration import ReadOnlyNetworkInventory

    stale = _fixture("n2-linux-cases.json")["cases"][0]["raw"]
    from controller.network_ir.linux import import_rtnetlink
    snapshot = import_rtnetlink(
        stale, scope="host:linux", observed_at=(datetime.now(timezone.utc) - timedelta(days=1)).isoformat(),
        max_age_seconds=1,
    )
    critical = dict(snapshot)
    critical["evidence"] = dict(snapshot["evidence"], observed_at=datetime.now(timezone.utc).isoformat())
    critical["extensions"] = [{"namespace": "test", "name": "unknown", "critical": True, "value": {"x": 1}}]
    assert analyze(snapshot, now=datetime.now(timezone.utc).isoformat(), operation="inventory").status.value == "indeterminate"
    assert analyze(critical, now=datetime.now(timezone.utc).isoformat(), operation="inventory").status.value == "indeterminate"

    registry = ReadOnlyNetworkInventory()
    registry.publish_batch({"host:linux": critical})
    registry.record_refresh_failure("host:linux", "fixture refresh failed")
    retained = registry.get("host:linux")
    assert retained is not None
    assert retained["evidence"]["observed_at"] == critical["evidence"]["observed_at"]
    assert registry.refresh_error("host:linux") == "fixture refresh failed"
