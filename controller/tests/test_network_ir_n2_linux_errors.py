import json
from pathlib import Path

import pytest

from controller.network_ir.linux import import_nftables, import_rtnetlink, lower_nftables
from controller.network_ir.model import analyze

FIXTURE = (Path(__file__).parents[1] / "network_ir" / "fixtures"
           / "linux-live-debian12-empty-error-2026-12-03.json")
NOW = "2026-12-03T16:30:00Z"
DATA = json.loads(FIXTURE.read_text())


@pytest.mark.parametrize("case", DATA["cases"], ids=lambda c: c["id"])
def test_empty_and_error_observations_import_with_expected_status(case):
    expected = case["expected"]
    rtnetlink = import_rtnetlink(case["rtnetlink"], scope=case["scope"], observed_at=NOW)
    nftables = import_nftables(case["nftables"], scope=case["scope"], observed_at=NOW)

    assert rtnetlink["evidence"]["status"] == expected["rtnetlink_status"]
    assert rtnetlink["evidence"]["errors"] == expected["rtnetlink_errors"]
    assert len(rtnetlink["interfaces"]) == expected["interface_count"]
    assert len(rtnetlink["routes"]) == expected["route_count"]
    assert nftables["evidence"]["status"] == expected["nftables_status"]
    assert nftables["evidence"]["errors"] == expected["nftables_errors"]
    assert lower_nftables(nftables)["status"] == "unsupported"


@pytest.mark.parametrize("case", DATA["cases"], ids=lambda c: c["id"])
def test_incomplete_observation_never_claims_exact_inventory(case):
    rtnetlink = import_rtnetlink(case["rtnetlink"], scope=case["scope"], observed_at=NOW)
    if case["expected"]["rtnetlink_status"] == "complete":
        assert rtnetlink["operation_support"] == {"inventory": "exact"}
    else:
        assert rtnetlink["operation_support"] == {}
    assert rtnetlink["policy"]["default"] == "unknown"


def test_empty_namespace_nft_ruleset_is_still_indeterminate_for_policy():
    case = next(c for c in DATA["cases"] if c["id"] == "netns-empty")
    snapshot = import_nftables(case["nftables"], scope=case["scope"], observed_at=NOW)
    assert analyze(snapshot, now=NOW, operation="isolate").status.value == "indeterminate"


def test_failure_transcriptions_are_all_nonzero_exits_with_no_usable_json():
    for name, failure in DATA["failures"].items():
        assert failure["exit_code"] != 0, name
        assert failure["stderr"], name
        with pytest.raises(json.JSONDecodeError):
            json.loads(failure["stdout"])
