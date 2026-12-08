import json
from pathlib import Path

import pytest

from controller.network_ir.model import OperationStatus
from controller.network_ir.routeros import RouterOSProvider

FIXTURES = Path(__file__).parents[1] / "network_ir" / "fixtures" / "routeros-cases.json"
LIVE_FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "routeros-live-rb5009-2026-12-03.json"
CHR_FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "routeros-live-chr-7.25.2-2026-12-03.json"
NOW = "2026-01-01T00:00:00Z"


def cases():
    return {item["id"]: item for item in json.loads(FIXTURES.read_text())["cases"]}


def chr_cases():
    fixture = json.loads(CHR_FIXTURE.read_text())
    return fixture["scope"], {item["id"]: item for item in fixture["cases"]}


@pytest.mark.parametrize("case_id", ["factory-empty", "test-bridge-vlan999"])
def test_sanitized_chr_rest_observation_imports_without_inference(case_id):
    scope, all_cases = chr_cases()
    case = all_cases[case_id]
    provider = RouterOSProvider()
    snapshot = provider.import_snapshot(case["raw"], scope=scope)

    assert snapshot["evidence"]["status"] == case["expected"]["status"]
    assert len(snapshot["interfaces"]) == case["expected"]["interface_count"]
    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    result = provider.evaluate(snapshot, operation="inventory", now=snapshot["evidence"]["observed_at"])
    assert result.status is OperationStatus.EXACT


@pytest.mark.parametrize("case_id", ["factory-empty", "guest-only-drop-rule"])
def test_chr_firewall_observation_is_preserved_but_not_lowered(case_id):
    fixture = json.loads(CHR_FIXTURE.read_text())
    case = {item["id"]: item for item in fixture["firewall_observation"]["cases"]}[case_id]
    raw = dict(chr_cases()[1]["factory-empty"]["raw"], **case["raw"])
    provider = RouterOSProvider()
    snapshot = provider.import_snapshot(raw, scope=fixture["scope"])

    additional = snapshot["extensions"][0]["value"]["additional"]
    assert additional["firewall_filter"] == case["raw"]["firewall_filter"]
    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    result = provider.evaluate(snapshot, operation="allow-traffic", now=snapshot["evidence"]["observed_at"])
    assert result.status is OperationStatus.INDETERMINATE


def test_chr_rest_values_and_missing_offload_are_not_interpreted():
    scope, all_cases = chr_cases()
    case = all_cases["test-bridge-vlan999"]
    snapshot = RouterOSProvider().import_snapshot(case["raw"], scope=scope)
    interface = snapshot["interfaces"][0]

    # CHR bridge ports report no hw field; no offload state is invented.
    assert "offload" not in interface
    # REST returns string booleans; the importer keeps them as observed.
    assert interface["routeros"]["pvid"] == "999"
    assert snapshot["provider_observations"]["bridges"][0]["vlan-filtering"] == "true"
    vlans = snapshot["provider_observations"]["vlan_entries"]
    assert len(vlans) == case["expected"]["vlan_row_count"]
    assert sum(v["dynamic"] == "true" for v in vlans) == case["expected"]["dynamic_vlan_row_count"]
    policy = RouterOSProvider().evaluate(snapshot, operation="allow-traffic", now=NOW)
    assert policy.status is OperationStatus.INDETERMINATE


def test_sanitized_live_rb5009_observation_imports_without_inference():
    fixture = json.loads(LIVE_FIXTURE.read_text())
    provider = RouterOSProvider()
    snapshot = provider.import_snapshot(fixture["raw"], scope=fixture["scope"])
    assert snapshot["evidence"]["status"] == "complete"
    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    assert len(snapshot["interfaces"]) == 8
    configured = {item["name"]: item["offload"] for item in snapshot["interfaces"]}
    assert configured["sfp-sfpplus1"] == {"configured": True, "operational": True}
    assert configured["ether7"] == {"configured": True, "operational": None}
    result = provider.evaluate(snapshot, operation="inventory", now=snapshot["evidence"]["observed_at"])
    assert result.status is OperationStatus.EXACT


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


def test_unknown_routeros_variant_is_preserved_but_not_interpreted():
    raw = {"bridge": [{"name": "bridge1", "vlan-filtering": "future-mode"}],
           "bridge_ports": [{"interface": "ether2", "hw_configured": "future-state"}],
           "bridge_vlans": [{"vlan_ids": "all-future", "tagged": ["ether2"]}]}
    snapshot = RouterOSProvider().import_snapshot(raw, scope="router:fixture")

    assert snapshot["evidence"]["status"] == "complete"
    assert snapshot["interfaces"][0]["offload"] == {
        "configured": "future-state", "operational": None}
    assert snapshot["interfaces"][0]["routeros"]["hw_configured"] == "future-state"
    assert snapshot["provider_observations"]["vlan_entries"] == raw["bridge_vlans"]
    assert snapshot["policy"] == {"default": "unknown", "rules": []}


def test_support_is_scoped_to_observed_inventory_operation():
    snapshot = RouterOSProvider().import_snapshot(cases()["success"]["raw"], scope="router:fixture")
    provider = RouterOSProvider()

    assert snapshot["operation_support"] == {"inventory": "exact"}
    unsupported = provider.evaluate(snapshot, operation="write-vlan", now=NOW)
    assert unsupported.status is OperationStatus.INDETERMINATE
    assert any("policy evidence was not observed" in item.reason for item in unsupported.residuals)


def test_vlan_rows_remain_topology_and_unobserved_policy_is_indeterminate():
    snapshot = RouterOSProvider().import_snapshot(cases()["success"]["raw"], scope="router:fixture")
    assert snapshot["provider_observations"]["vlan_entries"] == cases()["success"]["raw"]["bridge_vlans"]
    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    provider = RouterOSProvider()
    observed_at = snapshot["evidence"]["observed_at"]
    inventory = provider.evaluate(snapshot, operation="inventory", now=observed_at)
    policy = provider.evaluate(snapshot, operation="allow-traffic", now=observed_at)
    assert inventory.status is OperationStatus.EXACT
    assert policy.status is OperationStatus.INDETERMINATE
    assert "policy evidence was not observed" in policy.residuals[0].reason


@pytest.mark.parametrize("case_id", ["partial", "unavailable"])
def test_incomplete_inventory_is_not_declared_supported(case_id):
    snapshot = RouterOSProvider().import_snapshot(cases()[case_id]["raw"], scope="router:fixture")

    assert snapshot["operation_support"].get("inventory") is None
    result = RouterOSProvider().evaluate(snapshot, operation="inventory", now=NOW)
    assert result.status is OperationStatus.INDETERMINATE
    assert any("partial or stale" in residual.reason for residual in result.residuals)


def test_explicit_policy_input_lowers_offline_without_vlan_inference():
    snapshot = RouterOSProvider().import_snapshot(cases()["success"]["raw"], scope="router:fixture")
    snapshot["policy"] = {"default": "deny", "rules":[
        {"order": 0, "action": "allow", "selector": {"vlan": 20}}
    ]}
    snapshot["operation_support"] = {"allow-traffic": "exact"}
    result = RouterOSProvider().evaluate(snapshot, operation="allow-traffic",
                                        now=snapshot["evidence"]["observed_at"])
    assert result.status is OperationStatus.EXACT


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


def _rest_client(monkeypatch, handler):
    import httpx
    from controller.net_integrations import mikrotik

    real = httpx.AsyncClient

    def factory(*args, **kwargs):
        kwargs["transport"] = httpx.MockTransport(handler)
        return real(*args, **kwargs)

    monkeypatch.setattr(mikrotik.httpx, "AsyncClient", factory)
    transport = mikrotik._RestTransport("192.0.2.1", "u", "p")

    class Client:
        async def _call(self, method, path):
            return await transport.call(method, path)

    return Client()


@pytest.mark.asyncio
@pytest.mark.parametrize("status", [401, 404, 500])
async def test_rest_http_errors_are_partial_not_empty_success(monkeypatch, status):
    import httpx

    def handler(request):
        if request.url.path.endswith("/bridge/vlan"):
            return httpx.Response(status, json={"error": status, "message": "fixture"})
        return httpx.Response(200, json=[])

    raw = await RouterOSProvider(_rest_client(monkeypatch, handler)).read_raw()
    assert raw["_read_errors"] == {"bridge_vlans": "unavailable"}
    snapshot = RouterOSProvider().import_snapshot(raw, scope="router:chr-fixture")
    assert snapshot["evidence"]["status"] == "partial"
    assert snapshot["operation_support"] == {}


@pytest.mark.asyncio
async def test_rest_timeout_and_all_errors_are_unavailable(monkeypatch):
    import httpx

    def handler(request):
        raise httpx.ConnectTimeout("fixture timeout", request=request)

    raw = await RouterOSProvider(_rest_client(monkeypatch, handler)).read_raw()
    assert set(raw["_read_errors"]) == {"bridge", "bridge_ports", "bridge_vlans",
                                        "firewall_filter", "firewall_nat",
                                        "firewall_address_list"}
    snapshot = RouterOSProvider().import_snapshot(raw, scope="router:chr-fixture")
    assert snapshot["evidence"]["status"] == "unavailable"
    result = RouterOSProvider().evaluate(snapshot, operation="inventory", now=NOW)
    assert result.status is OperationStatus.INDETERMINATE


@pytest.mark.asyncio
async def test_rest_empty_body_is_not_reported_as_complete(monkeypatch):
    import httpx

    def handler(request):
        return httpx.Response(200, content=b"")

    raw = await RouterOSProvider(_rest_client(monkeypatch, handler)).read_raw()
    snapshot = RouterOSProvider().import_snapshot(raw, scope="router:chr-fixture")
    assert snapshot["evidence"]["status"] != "complete"

@pytest.mark.asyncio
async def test_firewall_reads_are_opaque_and_failures_do_not_downgrade_inventory(monkeypatch):
    import httpx

    rule = {"chain": "forward", "action": "drop"}

    def handler(request):
        if request.url.path.endswith("/firewall/filter"):
            return httpx.Response(200, json=[rule])
        if request.url.path.endswith("/firewall/address-list"):
            return httpx.Response(500, json={"error": 500})
        return httpx.Response(200, json=[])

    provider = RouterOSProvider(_rest_client(monkeypatch, handler))
    raw = await provider.read_raw()
    assert raw["firewall_filter"] == [rule]
    assert raw["_read_errors"] == {"firewall_address_list": "unavailable"}
    snapshot = provider.import_snapshot(raw, scope="router:chr-fixture")
    assert snapshot["evidence"]["status"] == "complete"
    assert snapshot["evidence"]["optional_read_errors"] == {"firewall_address_list": "unavailable"}
    assert snapshot["provider_observations"]["read_errors"] == {"firewall_address_list": "unavailable"}
    assert snapshot["operation_support"] == {"inventory": "exact"}
    assert snapshot["extensions"][0]["value"]["additional"]["firewall_filter"] == [rule]
    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    inventory = provider.evaluate(snapshot, operation="inventory", now=snapshot["evidence"]["observed_at"])
    assert inventory.status is OperationStatus.EXACT
    result = provider.evaluate(snapshot, operation="allow-traffic", now=snapshot["evidence"]["observed_at"])
    assert result.status is OperationStatus.INDETERMINATE

def test_bridge_read_error_still_makes_snapshot_partial_with_firewall_error():
    raw = {"bridge": [], "bridge_ports": [], "bridge_vlans": [], "firewall_filter": [],
           "_read_errors": {"bridge_vlans": "unavailable", "firewall_nat": "OSError"}}
    snapshot = RouterOSProvider().import_snapshot(raw, scope="router:test")
    assert snapshot["evidence"]["status"] == "partial"
    assert snapshot["evidence"]["optional_read_errors"] == {"firewall_nat": "OSError"}

def test_complete_read_has_no_optional_errors_key():
    raw = {"bridge": [], "bridge_ports": [], "bridge_vlans": []}
    snapshot = RouterOSProvider().import_snapshot(raw, scope="router:test")
    assert "optional_read_errors" not in snapshot["evidence"]

PROVIDER_CASES = ["factory-empty", "rule-and-address-list-present", "after-removal-empty"]

@pytest.mark.parametrize("case_id", PROVIDER_CASES)
def test_provider_captured_firewall_cases_import_as_opaque_evidence(case_id):
    fixture = json.loads(CHR_FIXTURE.read_text())
    section = fixture["provider_firewall_observation"]
    assert [c["id"] for c in section["cases"]] == PROVIDER_CASES
    assert "Sanitized transcription" in section["sanitization"]
    case = {c["id"]: c for c in section["cases"]}[case_id]
    provider = RouterOSProvider()
    snapshot = provider.import_snapshot(case["raw"], scope=fixture["scope"])

    assert snapshot["evidence"]["status"] == "complete"
    additional = snapshot["extensions"][0]["value"]["additional"]
    for key in ("firewall_filter", "firewall_nat", "firewall_address_list"):
        assert additional[key] == case["raw"][key]
    assert snapshot["policy"] == {"default": "unknown", "rules": []}
    assert provider.evaluate(snapshot, operation="inventory",
                             now=snapshot["evidence"]["observed_at"]).status is OperationStatus.EXACT
    assert provider.evaluate(snapshot, operation="allow-traffic",
                             now=snapshot["evidence"]["observed_at"]).status is OperationStatus.INDETERMINATE

def test_provider_captured_cases_preserve_strings_and_contain_no_identifiers():
    section = json.loads(CHR_FIXTURE.read_text())["provider_firewall_observation"]
    cases = {c["id"]: c["raw"] for c in section["cases"]}
    assert cases["factory-empty"] == cases["after-removal-empty"]
    assert all(cases["factory-empty"][k] == [] for k in cases["factory-empty"])
    present = cases["rule-and-address-list-present"]
    assert present["firewall_nat"] == []
    assert len(present["firewall_filter"]) == 1 and len(present["firewall_address_list"]) == 1
    rule = present["firewall_filter"][0]
    assert rule == {"chain": "forward", "action": "drop", "protocol": "tcp", "dst-port": "9",
                    "bytes": "0", "packets": "0", "dynamic": "false", "invalid": "false",
                    "comment": "ozma-nettest"}
    assert present["firewall_address_list"][0] == {
        "list": "ozma-nettest", "address": "192.0.2.9", "comment": "ozma-nettest",
        "disabled": "false", "dynamic": "false"}
    text = json.dumps(section["cases"])
    assert ".id" not in text and "creation-time" not in text
