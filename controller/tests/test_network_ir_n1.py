import json
from pathlib import Path

from controller.network_ir.model import OperationStatus, analyze, validate_snapshot


FIXTURES = Path(__file__).parents[1] / "network_ir" / "fixtures" / "n1-cases.json"
NOW = "2026-01-01T00:00:00Z"


def cases():
    return {c["id"]: c for c in json.loads(FIXTURES.read_text())["cases"]}


def test_golden_required_case_coverage():
    assert set(cases()) == {
        "scoped-rename-reimport", "connector-directions",
        "ordered-vlan-default-policy", "ip-and-non-ip-selectors",
        "unknown-critical-extension", "partial-evidence", "stale-evidence",
        "model-firmware-deviation", "result-matrix", "routeros-bridge-vlan-offload",
    }


def test_identity_survives_name_change_but_scope_is_part_of_identity():
    item = cases()["scoped-rename-reimport"]
    old, new, other = item["snapshot"]["interfaces"][0], item["rename_reimport"]["same_identity"], item["rename_reimport"]["different_scope"]
    assert (old["scope"], old["resource_id"]) == (new["scope"], new["resource_id"])
    assert (old["scope"], old["resource_id"]) != (other["scope"], other["resource_id"])


def test_connector_sharing_and_directional_ports_validate():
    assert validate_snapshot(cases()["connector-directions"]["snapshot"]) == []


def test_rule_order_and_default_are_explicit():
    snap = cases()["ordered-vlan-default-policy"]["snapshot"]
    assert snap["policy"]["default"] == "deny"
    assert validate_snapshot(snap) == []
    snap["policy"]["rules"][0]["order"] = 1
    assert any("order must equal" in e for e in validate_snapshot(snap))


def test_selector_profiles_include_ipv4_ipv6_and_non_ip():
    selectors = cases()["ip-and-non-ip-selectors"]["selectors"]
    assert {s["profile"] for s in selectors} == {"ietf:ipv4", "ietf:ipv6", "linux:socketcan"}


def test_critical_extension_and_evidence_fail_closed_with_residuals():
    cs = cases()
    for case_id in ("unknown-critical-extension", "partial-evidence", "stale-evidence"):
        case = cs[case_id]
        result = analyze(case["snapshot"], now=NOW, operation="isolate")
        assert result.status is OperationStatus.INDETERMINATE
        assert result.residuals and case["expected"]["residual"].lower() in result.residuals[0].reason.lower()


def test_applicable_model_deviation_changes_operation_result():
    result = analyze(cases()["model-firmware-deviation"]["snapshot"], now=NOW, operation="isolate")
    assert result.status is OperationStatus.UNSUPPORTED
    assert result.residuals


def test_exact_unsupported_indeterminate_results_and_residuals():
    base = cases()["scoped-rename-reimport"]["snapshot"]
    base["operation_support"] = {"op": "exact"}
    assert analyze(base, now=NOW, operation="op").status is OperationStatus.EXACT
    base["operation_support"]["op"] = "unsupported"
    unsupported = analyze(base, now=NOW, operation="op")
    assert unsupported.status is OperationStatus.UNSUPPORTED and unsupported.residuals
    base["evidence"]["status"] = "unavailable"
    indeterminate = analyze(base, now=NOW, operation="op")
    assert indeterminate.status is OperationStatus.INDETERMINATE and indeterminate.residuals


def test_routeros_fixture_keeps_configured_and_operational_offload_separate():
    case = cases()["routeros-bridge-vlan-offload"]
    port = case["raw"]["bridge_ports"][0]
    assert case["expected"]["offload"] == {
        "configured": port["hw_configured"],
        "operational": port["hw_operational"],
    }
    assert case["expected"]["status"] == "partial"
    assert "unavailable" in case["expected"]["residual"]
