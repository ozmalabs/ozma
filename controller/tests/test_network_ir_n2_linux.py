import json
from pathlib import Path

from controller.network_ir.linux import import_nftables, import_rtnetlink, lower_nftables, supported_operations
from controller.network_ir.model import analyze


FIXTURES = Path(__file__).parents[1] / "network_ir" / "fixtures" / "n2-linux-cases.json"
LIVE_FIXTURE = Path(__file__).parents[1] / "network_ir" / "fixtures" / "linux-live-debian12-nat-2026-12-03.json"
NOW = "2026-01-01T00:00:00Z"


def cases():
    return {c["id"]: c for c in json.loads(FIXTURES.read_text())["cases"]}


def test_rtnetlink_fixture_result_matrix_and_raw_preservation():
    for name in ("rtnetlink-complete", "rtnetlink-empty", "rtnetlink-partial", "rtnetlink-unavailable"):
        case = cases()[name]
        result = import_rtnetlink(case["raw"], scope=case["scope"], observed_at=NOW)
        assert result["evidence"]["status"] == case["expected"]["status"]
        assert len(result["interfaces"]) == case["expected"]["interfaces"]
        if case["raw"] is not None:
            assert result["evidence"]["raw"] == case["raw"]
    complete = import_rtnetlink(cases()["rtnetlink-complete"]["raw"], scope="host:fixture", observed_at=NOW)
    assert complete["routes"] == cases()["rtnetlink-complete"]["raw"]["routes"]
    assert complete["interfaces"][1]["raw"]["link"]["linkinfo"]["data"]["id"] == 20
    assert complete["policy"]["default"] == "unknown"
    partial = import_rtnetlink(cases()["rtnetlink-partial"]["raw"], scope="host:partial", observed_at=NOW)
    assert "routes observation unavailable" in partial["evidence"]["errors"]
    assert partial["interfaces"][0]["raw"]["link"]["vendor_extension"] == {"x": 1}


def test_nftables_fixture_import_and_offline_lowering_are_non_mutating():
    for name in ("nftables-scoped-import", "nftables-empty", "nftables-partial", "nftables-unavailable"):
        case = cases()[name]
        snapshot = import_nftables(case["raw"], scope=case["scope"], observed_at=NOW)
        assert snapshot["evidence"]["status"] == case["expected"]["status"]
        assert snapshot["evidence"]["raw"] == case["raw"]
        assert snapshot["policy"]["default"] == "unknown"
        lowered = lower_nftables(snapshot)
        assert lowered["status"] == "unsupported"
        assert lowered["ruleset"] is None
        assert lowered["raw_preserved"] == case["raw"]
    assert supported_operations()["apply-nftables"] == "unsupported"
    assert supported_operations()["configure-route"] == "unsupported"


def test_nft_error_field_makes_evidence_partial_not_complete():
    raw = {"nftables": [], "error": "permission denied"}
    snapshot = import_nftables(raw, scope="host:partial", observed_at=NOW)
    assert snapshot["evidence"]["status"] == "partial"
    assert snapshot["evidence"]["raw"] == raw


def test_nftables_missing_or_mismatched_scope_is_partial_with_residual():
    for raw in ({"nftables": []}, {"scope": "host:other", "nftables": []}):
        snapshot = import_nftables(raw, scope="host:requested", observed_at=NOW)
        assert snapshot["evidence"]["status"] == "partial"
        assert snapshot["evidence"]["errors"]
        assert snapshot["operation_support"] == {}
        assert snapshot["policy"]["default"] == "unknown"


def test_opaque_critical_nftables_rules_make_analysis_indeterminate():
    snapshot = import_nftables(
        {"scope": "host:opaque", "nftables": [{"rule": "unknown"}]},
        scope="host:opaque", observed_at=NOW,
    )
    result = analyze(snapshot, now=NOW, operation="isolate")
    assert result.status.value == "indeterminate"
    assert any("critical extension" in residual.reason for residual in result.residuals)


def test_sanitized_debian12_live_observation_preserves_conservative_results():
    case = json.loads(LIVE_FIXTURE.read_text())
    observed_at = "2026-12-03T16:10:00Z"
    rtnetlink = import_rtnetlink(case["rtnetlink"], scope=case["scope"], observed_at=observed_at)
    nftables = import_nftables(case["nftables"], scope=case["scope"], observed_at=observed_at)

    assert rtnetlink["evidence"]["status"] == case["expected"]["rtnetlink_status"]
    assert len(rtnetlink["interfaces"]) == case["expected"]["interface_count"]
    assert len(rtnetlink["routes"]) == case["expected"]["included_route_count"]
    assert rtnetlink["policy"]["default"] == case["expected"]["policy_default"]
    assert nftables["evidence"]["status"] == case["expected"]["nftables_status"]
    assert lower_nftables(nftables)["status"] == case["expected"]["nftables_lowering"]
    result = analyze(nftables, now=observed_at, operation="isolate")
    assert result.status.value == case["expected"]["nftables_policy_analysis"]
